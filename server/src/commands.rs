use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::ReentrantMutex;
use tokio::sync::oneshot;
use tonic::Status;

use crate::ids::{CommandId, CommandIdAllocator, GroupId};
use crate::proto;
use crate::state::StateCache;

/// The kind of a [`Command`], and so the unit in which a [`CommandSink`] claims
/// what it can execute.
///
/// Mirrors [`proto::CommandKind`] minus `UNSPECIFIED`: a sink cannot claim, and
/// a command cannot be, "no kind". Variants are in wire-number order, which
/// the derived ordering relies on to report supported kinds in a stable order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CommandKind {
    Move,
    SearchAndDestroy,
    DefendZone,
    Patrol,
    Support,
    Stop,
}

impl CommandKind {
    /// Every kind, for sinks that execute the whole command set.
    pub const ALL: &'static [CommandKind] = &[
        CommandKind::Move,
        CommandKind::SearchAndDestroy,
        CommandKind::DefendZone,
        CommandKind::Patrol,
        CommandKind::Support,
        CommandKind::Stop,
    ];
}

impl From<CommandKind> for proto::CommandKind {
    fn from(kind: CommandKind) -> Self {
        match kind {
            CommandKind::Move => proto::CommandKind::Move,
            CommandKind::SearchAndDestroy => proto::CommandKind::SearchAndDestroy,
            CommandKind::DefendZone => proto::CommandKind::DefendZone,
            CommandKind::Patrol => proto::CommandKind::Patrol,
            CommandKind::Support => proto::CommandKind::Support,
            CommandKind::Stop => proto::CommandKind::Stop,
        }
    }
}

/// Reason reported for a command whose kind the sink did not claim.
pub(crate) const NOT_SUPPORTED: &str = "not supported";

/// A command as an engine receives it: validated, and with every reference the
/// [`StateCache`] can resolve already resolved, so a [`CommandSink`] never has
/// to handle a missing field or look up a location.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Move {
        group_id: GroupId,
        position: proto::CommandTarget,
    },
    SearchAndDestroy {
        group_id: GroupId,
        position: proto::CommandTarget,
    },
    /// Carries only where to defend: a request naming a zone instead has it
    /// replaced by the zone's center before it becomes a [`Command`].
    DefendZone {
        group_id: GroupId,
        position: proto::CommandTarget,
    },
    Patrol {
        group_id: GroupId,
        waypoints: Vec<proto::CommandTarget>,
        loop_: bool,
    },
    Support {
        supporter_group_id: GroupId,
        supported_group_id: GroupId,
        support_type: String,
    },
    Stop {
        group_id: GroupId,
    },
}

impl Command {
    /// The group that must be dispatched to (and looked up in the cache
    /// before dispatching, for [`Command::Support`] this is the supporting
    /// group, since it is the one that receives the order).
    pub fn group_id(&self) -> &GroupId {
        match self {
            Command::Move { group_id, .. }
            | Command::SearchAndDestroy { group_id, .. }
            | Command::DefendZone { group_id, .. }
            | Command::Patrol { group_id, .. }
            | Command::Stop { group_id } => group_id,
            Command::Support {
                supporter_group_id, ..
            } => supporter_group_id,
        }
    }

    pub fn kind(&self) -> CommandKind {
        match self {
            Command::Move { .. } => CommandKind::Move,
            Command::SearchAndDestroy { .. } => CommandKind::SearchAndDestroy,
            Command::DefendZone { .. } => CommandKind::DefendZone,
            Command::Patrol { .. } => CommandKind::Patrol,
            Command::Support { .. } => CommandKind::Support,
            Command::Stop { .. } => CommandKind::Stop,
        }
    }
}

/// A well-formed [`proto::SendCommandRequest`] whose references have not been
/// checked against the cache yet. Separate from [`Command`] so that an
/// unresolved zone cannot be dispatched to an engine.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CommandRequest {
    Complete(Command),
    DefendNamedZone { group_id: GroupId, zone_id: String },
}

impl CommandRequest {
    pub(crate) fn kind(&self) -> CommandKind {
        match self {
            CommandRequest::Complete(command) => command.kind(),
            CommandRequest::DefendNamedZone { .. } => CommandKind::DefendZone,
        }
    }

    /// Checks the groups and zone the request names against `state`. `Err` is
    /// the reason to report: failing here spares the engine a command it has
    /// nothing to act on, and every adapter the lookups.
    pub(crate) fn resolve(self, state: &StateCache) -> Result<Command, String> {
        let require_group = |label: &str, id: &GroupId| match state.has_group(id) {
            true => Ok(()),
            false => Err(format!("unknown {label} {id}")),
        };
        match self {
            CommandRequest::Complete(command) => {
                require_group("group", command.group_id())?;
                if let Command::Support {
                    supported_group_id, ..
                } = &command
                {
                    require_group("supported group", supported_group_id)?;
                }
                Ok(command)
            }
            CommandRequest::DefendNamedZone { group_id, zone_id } => {
                require_group("group", &group_id)?;
                let center = state
                    .get_location(&zone_id)
                    .ok_or_else(|| format!("unknown zone {zone_id}"))?
                    .position
                    .ok_or_else(|| format!("zone {zone_id} has no position"))?;
                Ok(Command::DefendZone {
                    group_id,
                    position: proto::CommandTarget {
                        x: center.x,
                        y: center.y,
                        // A zone is an area of ground, so its defenders go to
                        // the surface rather than to an exact altitude.
                        z: None,
                    },
                })
            }
        }
    }

    pub(crate) fn from_proto(request: proto::SendCommandRequest) -> Result<Self, Status> {
        use proto::send_command_request::Command as Oneof;

        let require_position = |position: Option<proto::CommandTarget>| {
            position.ok_or_else(|| Status::invalid_argument("position is required"))
        };
        let require_group_id = |group_id: String| -> Result<GroupId, Status> {
            if group_id.is_empty() {
                return Err(Status::invalid_argument("group_id is required"));
            }
            Ok(group_id.into())
        };

        let command = match request
            .command
            .ok_or_else(|| Status::invalid_argument("command is required"))?
        {
            Oneof::Move(c) => Command::Move {
                group_id: require_group_id(c.group_id)?,
                position: require_position(c.position)?,
            },
            Oneof::SearchAndDestroy(c) => Command::SearchAndDestroy {
                group_id: require_group_id(c.group_id)?,
                position: require_position(c.position)?,
            },
            Oneof::DefendZone(c) => {
                let group_id = require_group_id(c.group_id)?;
                match c.position {
                    Some(position) => Command::DefendZone { group_id, position },
                    None if c.zone_id.is_empty() => {
                        return Err(Status::invalid_argument("position or zone_id is required"));
                    }
                    None => {
                        return Ok(CommandRequest::DefendNamedZone {
                            group_id,
                            zone_id: c.zone_id,
                        });
                    }
                }
            }
            Oneof::Patrol(c) => {
                if c.waypoints.is_empty() {
                    return Err(Status::invalid_argument("waypoints must not be empty"));
                }
                Command::Patrol {
                    group_id: require_group_id(c.group_id)?,
                    waypoints: c.waypoints,
                    loop_: c.r#loop,
                }
            }
            Oneof::Support(c) => {
                if c.supported_group_id.is_empty() {
                    return Err(Status::invalid_argument("supported_group_id is required"));
                }
                if c.support_type.is_empty() {
                    return Err(Status::invalid_argument("support_type is required"));
                }
                if c.supporter_group_id == c.supported_group_id {
                    return Err(Status::invalid_argument("a group cannot support itself"));
                }
                Command::Support {
                    supporter_group_id: require_group_id(c.supporter_group_id)?,
                    supported_group_id: c.supported_group_id.into(),
                    support_type: c.support_type,
                }
            }
            Oneof::Stop(c) => Command::Stop {
                group_id: require_group_id(c.group_id)?,
            },
        };
        Ok(CommandRequest::Complete(command))
    }
}

/// Outcome of a dispatched command, reported back through
/// [`Dispatcher::complete`] once the engine acknowledges it (or through a
/// timeout/cancellation if it never does).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandOutcome {
    Success,
    Failure(String),
}

/// Implemented by engines (e.g. the Arma 3 plugin) to actually carry out a
/// dispatched command. Expected to return promptly; the real work happens
/// asynchronously, acknowledged later via [`Dispatcher::complete`].
pub trait CommandSink: Send + Sync {
    /// The kinds of command this sink can execute. Required, with no default,
    /// so a new engine has to decide rather than silently claim everything
    /// (or nothing). The [`Dispatcher`] reads it once and never passes
    /// [`CommandSink::dispatch`] a command of any other kind; the same list is
    /// what clients see in `SimulationInfo.supported_commands`.
    fn supported(&self) -> &[CommandKind];

    /// Only called with a command whose [`Command::kind`] is in
    /// [`CommandSink::supported`].
    fn dispatch(&self, id: CommandId, command: &Command);
}

type Pending = ReentrantMutex<RefCell<HashMap<CommandId, oneshot::Sender<CommandOutcome>>>>;

/// Tracks commands sent to the engine until they are acknowledged. Owns the
/// single [`CommandSink`] commands are dispatched through.
pub struct Dispatcher {
    sink: Arc<dyn CommandSink>,
    // Copied from the sink at construction, sorted and unique, so the list
    // clients are told about and the one `send()` enforces are the same value
    // and cannot drift apart.
    supported: Vec<CommandKind>,
    timeout: Duration,
    ids: CommandIdAllocator,
    // A *reentrant* mutex, deliberately: `send()` holds this across the call
    // to `sink.dispatch()`, and a `CommandSink` that acknowledges
    // synchronously (calling back into `complete()`/`cancel_all()` from
    // the same thread, inside `dispatch()`) needs that reentrant call to
    // succeed rather than deadlock on a lock its own caller already holds.
    pending: Pending,
}

impl Dispatcher {
    pub fn new(sink: Arc<dyn CommandSink>, timeout: Duration) -> Self {
        let mut supported = sink.supported().to_vec();
        supported.sort_unstable();
        supported.dedup();
        Self {
            sink,
            supported,
            timeout,
            ids: CommandIdAllocator::default(),
            pending: ReentrantMutex::new(RefCell::new(HashMap::new())),
        }
    }

    /// The command kinds the sink claims, sorted and without repeats. The only
    /// kinds [`Dispatcher::send`] will pass on to it.
    pub fn supported(&self) -> &[CommandKind] {
        &self.supported
    }

    pub fn supports(&self, kind: CommandKind) -> bool {
        self.supported.contains(&kind)
    }

    /// Dispatches `command` and waits for the engine to acknowledge it via
    /// [`Dispatcher::complete`], up to the configured timeout. A kind the sink
    /// does not support fails as "not supported" without reaching it.
    pub async fn send(&self, command: Command) -> CommandOutcome {
        // This is the only path to `CommandSink::dispatch`, so checking here
        // (not in the gRPC layer) is what guarantees an embedder calling
        // `send` directly cannot hand a sink a kind it never claimed.
        if !self.supports(command.kind()) {
            return CommandOutcome::Failure(NOT_SUPPORTED.to_string());
        }
        let id = self.ids.next();
        let (tx, rx) = oneshot::channel();
        let _guard;
        {
            // insert() and dispatch() share this critical section with
            // cancel_all()'s drain, so the two are strictly ordered rather
            // than interleaved: cancel_all() can no longer remove this
            // entry (reporting "cancelled" to our caller) in the gap after
            // it's inserted but before the engine was actually told about
            // it, which would leave the caller and the engine disagreeing
            // about whether the command happened.
            let pending = self.pending.lock();
            pending.borrow_mut().insert(id, tx);
            // Constructed before dispatch(), and while `pending` is still
            // held (the mutex is reentrant, so the guard's own drop can
            // re-lock it): if engine-owned `dispatch()` panics, unwinding
            // drops this guard and removes the entry, rather than leaking
            // it in `pending` forever.
            _guard = RemovePending {
                pending: &self.pending,
                id,
            };
            self.sink.dispatch(id, &command);
        }

        match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(outcome)) => outcome,
            // Sender was dropped without completing, e.g. via cancel_all().
            Ok(Err(_)) => CommandOutcome::Failure("cancelled".to_string()),
            Err(_) => CommandOutcome::Failure("timeout".to_string()),
        }
    }

    /// Acknowledges a previously dispatched command. Returns `false` if `id`
    /// is not (or no longer) pending, e.g. it already timed out.
    pub fn complete(&self, id: CommandId, outcome: CommandOutcome) -> bool {
        match self.pending.lock().borrow_mut().remove(&id) {
            Some(tx) => {
                let _ = tx.send(outcome);
                true
            }
            None => false,
        }
    }

    /// Fails every pending command, e.g. on a simulation reset.
    pub fn cancel_all(&self) {
        for (_, tx) in self.pending.lock().borrow_mut().drain() {
            let _ = tx.send(CommandOutcome::Failure("cancelled".to_string()));
        }
    }
}

/// Removes `id` from `pending` when dropped, regardless of why `send()`'s
/// future stopped running (completed normally, timed out, or was dropped
/// before either happened).
struct RemovePending<'a> {
    pending: &'a Pending,
    id: CommandId,
}

impl Drop for RemovePending<'_> {
    fn drop(&mut self) {
        self.pending.lock().borrow_mut().remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use parking_lot::Mutex;

    use super::*;

    fn move_command(group_id: &str) -> Command {
        Command::Move {
            group_id: GroupId::from(group_id),
            position: proto::CommandTarget::default(),
        }
    }

    fn oneof(command: proto::send_command_request::Command) -> proto::SendCommandRequest {
        proto::SendCommandRequest {
            command: Some(command),
        }
    }

    fn expect_err(result: Result<CommandRequest, Status>) -> Status {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(err) => err,
        }
    }

    #[test]
    fn from_proto_rejects_missing_command() {
        let err = expect_err(CommandRequest::from_proto(proto::SendCommandRequest {
            command: None,
        }));
        assert_eq!(err.code(), tonic::Code::InvalidArgument);
    }

    #[test]
    fn from_proto_rejects_empty_group_id() {
        let request = oneof(proto::send_command_request::Command::Move(
            proto::MoveCommand {
                position: Some(proto::CommandTarget::default()),
                group_id: String::new(),
            },
        ));
        assert_eq!(
            expect_err(CommandRequest::from_proto(request)).code(),
            tonic::Code::InvalidArgument
        );
    }

    #[test]
    fn from_proto_rejects_empty_support_type() {
        let request = oneof(proto::send_command_request::Command::Support(
            proto::SupportCommand {
                supporter_group_id: "g1".to_string(),
                supported_group_id: "g2".to_string(),
                support_type: String::new(),
            },
        ));
        assert_eq!(
            expect_err(CommandRequest::from_proto(request)).code(),
            tonic::Code::InvalidArgument
        );
    }

    #[test]
    fn from_proto_rejects_move_without_position() {
        let request = oneof(proto::send_command_request::Command::Move(
            proto::MoveCommand {
                position: None,
                group_id: "g1".to_string(),
            },
        ));
        assert_eq!(
            expect_err(CommandRequest::from_proto(request)).code(),
            tonic::Code::InvalidArgument
        );
    }

    #[test]
    fn from_proto_rejects_patrol_without_waypoints() {
        let request = oneof(proto::send_command_request::Command::Patrol(
            proto::PatrolCommand {
                group_id: "g1".to_string(),
                waypoints: Vec::new(),
                r#loop: false,
            },
        ));
        assert_eq!(
            expect_err(CommandRequest::from_proto(request)).code(),
            tonic::Code::InvalidArgument
        );
    }

    #[test]
    fn from_proto_accepts_valid_move() {
        let request = oneof(proto::send_command_request::Command::Move(
            proto::MoveCommand {
                position: Some(proto::CommandTarget {
                    x: 1.0,
                    y: 2.0,
                    z: Some(3.0),
                }),
                group_id: "g1".to_string(),
            },
        ));
        let command = match CommandRequest::from_proto(request) {
            Ok(CommandRequest::Complete(command)) => command,
            other => panic!("expected a complete command, got {other:?}"),
        };
        assert_eq!(command.group_id(), &GroupId::from("g1"));
    }

    fn defend(zone_id: &str, position: Option<proto::CommandTarget>) -> proto::SendCommandRequest {
        oneof(proto::send_command_request::Command::DefendZone(
            proto::DefendZoneCommand {
                group_id: "g1".to_string(),
                zone_id: zone_id.to_string(),
                position,
            },
        ))
    }

    fn support(supporter: &str, supported: &str) -> proto::SendCommandRequest {
        oneof(proto::send_command_request::Command::Support(
            proto::SupportCommand {
                supporter_group_id: supporter.to_string(),
                supported_group_id: supported.to_string(),
                support_type: "medical".to_string(),
            },
        ))
    }

    fn stop(group_id: &str) -> proto::SendCommandRequest {
        oneof(proto::send_command_request::Command::Stop(
            proto::StopCommand {
                group_id: group_id.to_string(),
            },
        ))
    }

    fn cache_with_groups(ids: &[&str]) -> StateCache {
        let state = StateCache::new();
        for id in ids {
            state.upsert_group(proto::Group {
                id: id.to_string(),
                ..Default::default()
            });
        }
        state
    }

    /// Parses and resolves, for the requests that are expected to be well-formed.
    fn resolve(request: proto::SendCommandRequest, state: &StateCache) -> Result<Command, String> {
        match CommandRequest::from_proto(request) {
            Ok(request) => request.resolve(state),
            Err(status) => panic!("unexpected {status}"),
        }
    }

    #[test]
    fn from_proto_rejects_incomplete_defend_support_and_stop() {
        let mut defend_without_group = defend("z1", None);
        if let Some(proto::send_command_request::Command::DefendZone(c)) =
            &mut defend_without_group.command
        {
            c.group_id.clear();
        }
        for (request, message) in [
            (defend("", None), "position or zone_id is required"),
            (defend_without_group, "group_id is required"),
            (support("", "g2"), "group_id is required"),
            (support("g1", ""), "supported_group_id is required"),
            (support("g1", "g1"), "a group cannot support itself"),
            (stop(""), "group_id is required"),
        ] {
            let err = expect_err(CommandRequest::from_proto(request));
            assert_eq!(err.code(), tonic::Code::InvalidArgument);
            assert_eq!(err.message(), message);
        }
    }

    #[test]
    fn defend_position_wins_over_the_zone() {
        let state = cache_with_groups(&["g1"]);
        let position = proto::CommandTarget {
            x: 1.0,
            y: 2.0,
            z: Some(3.0),
        };
        // Neither an empty nor an unknown zone matters once there is a position.
        for zone_id in ["", "nowhere"] {
            assert_eq!(
                resolve(defend(zone_id, Some(position)), &state),
                Ok(Command::DefendZone {
                    group_id: GroupId::from("g1"),
                    position,
                })
            );
        }
    }

    #[test]
    fn defend_zone_resolves_to_the_location_center_at_the_surface() {
        let state = cache_with_groups(&["g1"]);
        state.set_locations(vec![proto::Location {
            id: "z1".to_string(),
            position: Some(proto::Position {
                x: 10.0,
                y: 20.0,
                z: 30.0,
            }),
            ..Default::default()
        }]);
        assert_eq!(
            resolve(defend("z1", None), &state),
            Ok(Command::DefendZone {
                group_id: GroupId::from("g1"),
                position: proto::CommandTarget {
                    x: 10.0,
                    y: 20.0,
                    z: None,
                },
            })
        );
    }

    #[test]
    fn resolve_reports_what_is_unknown() {
        let state = cache_with_groups(&["g1"]);
        state.set_locations(vec![proto::Location {
            id: "nowhere".to_string(),
            position: None,
            ..Default::default()
        }]);
        for (request, reason) in [
            (defend("z9", None), "unknown zone z9"),
            (defend("nowhere", None), "zone nowhere has no position"),
            (support("g1", "g9"), "unknown supported group g9"),
            (support("g9", "g1"), "unknown group g9"),
            (stop("g9"), "unknown group g9"),
        ] {
            assert_eq!(resolve(request, &state), Err(reason.to_string()));
        }
        assert_eq!(
            resolve(defend("z9", None), &StateCache::new()),
            Err("unknown group g1".to_string())
        );
    }

    #[test]
    fn support_group_id_is_the_supporter() {
        let command = Command::Support {
            supporter_group_id: GroupId::from("supporter"),
            supported_group_id: GroupId::from("supported"),
            support_type: "resupply".to_string(),
        };
        assert_eq!(command.group_id(), &GroupId::from("supporter"));
    }

    fn a_patrol() -> Command {
        Command::Patrol {
            group_id: GroupId::from("g1"),
            waypoints: vec![proto::CommandTarget::default()],
            loop_: false,
        }
    }

    fn one_of_each_kind() -> Vec<Command> {
        vec![
            move_command("g1"),
            Command::SearchAndDestroy {
                group_id: GroupId::from("g1"),
                position: proto::CommandTarget::default(),
            },
            Command::DefendZone {
                group_id: GroupId::from("g1"),
                position: proto::CommandTarget::default(),
            },
            a_patrol(),
            Command::Support {
                supporter_group_id: GroupId::from("g1"),
                supported_group_id: GroupId::from("g2"),
                support_type: "resupply".to_string(),
            },
            Command::Stop {
                group_id: GroupId::from("g1"),
            },
        ]
    }

    #[test]
    fn kind_names_each_command_variant() {
        let kinds: Vec<CommandKind> = one_of_each_kind().iter().map(Command::kind).collect();
        assert_eq!(
            kinds,
            vec![
                CommandKind::Move,
                CommandKind::SearchAndDestroy,
                CommandKind::DefendZone,
                CommandKind::Patrol,
                CommandKind::Support,
                CommandKind::Stop,
            ]
        );
    }

    #[test]
    fn all_lists_every_kind_once_in_wire_order() {
        let wire: Vec<i32> = CommandKind::ALL
            .iter()
            .map(|kind| proto::CommandKind::from(*kind) as i32)
            .collect();
        assert_eq!(wire, vec![1, 2, 3, 4, 5, 6]);
        assert!(CommandKind::ALL.is_sorted());
    }

    /// Guards against a proto kind added without a matching domain kind:
    /// every wire value except `UNSPECIFIED` must be reachable from `ALL`.
    #[test]
    fn all_covers_every_specified_proto_kind() {
        let from_proto = (1..)
            .map_while(|value| proto::CommandKind::try_from(value).ok())
            .count();
        assert_eq!(from_proto, CommandKind::ALL.len());
    }

    /// Counts what reaches the sink, which is what "never reaches the engine"
    /// means for a rejected command.
    struct CountingSink {
        supported: &'static [CommandKind],
        dispatched: std::sync::atomic::AtomicUsize,
    }
    impl CountingSink {
        fn supporting(supported: &'static [CommandKind]) -> Arc<Self> {
            Arc::new(Self {
                supported,
                dispatched: std::sync::atomic::AtomicUsize::new(0),
            })
        }
        fn dispatched(&self) -> usize {
            self.dispatched.load(std::sync::atomic::Ordering::SeqCst)
        }
    }
    impl CommandSink for CountingSink {
        fn supported(&self) -> &[CommandKind] {
            self.supported
        }
        fn dispatch(&self, _id: CommandId, _command: &Command) {
            self.dispatched
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn send_rejects_an_unsupported_kind_without_dispatching() {
        let sink = CountingSink::supporting(&[CommandKind::Move]);
        let dispatcher = Dispatcher::new(sink.clone(), Duration::from_secs(5));

        let outcome = dispatcher.send(a_patrol()).await;

        assert_eq!(
            outcome,
            CommandOutcome::Failure("not supported".to_string())
        );
        assert_eq!(sink.dispatched(), 0);
        // Refused before an id was taken: the first command the sink does
        // accept still gets the first id.
        assert_eq!(dispatcher.ids.next(), CommandId(0));
    }

    #[tokio::test]
    async fn send_rejects_everything_when_the_sink_supports_nothing() {
        let sink = CountingSink::supporting(&[]);
        let dispatcher = Dispatcher::new(sink.clone(), Duration::from_secs(5));

        for command in one_of_each_kind() {
            assert_eq!(
                dispatcher.send(command).await,
                CommandOutcome::Failure("not supported".to_string())
            );
        }
        assert_eq!(sink.dispatched(), 0);
    }

    #[tokio::test]
    async fn send_still_dispatches_a_supported_kind() {
        tokio::time::pause();
        let sink = CountingSink::supporting(&[CommandKind::Move]);
        let dispatcher = Dispatcher::new(sink.clone(), Duration::from_millis(20));

        // The sink never acks, so reaching the timeout (not "not supported")
        // is what shows the command got through to it.
        let outcome = dispatcher.send(move_command("g1")).await;

        assert_eq!(outcome, CommandOutcome::Failure("timeout".to_string()));
        assert_eq!(sink.dispatched(), 1);
    }

    #[test]
    fn supported_is_sorted_and_deduplicated() {
        let sink = CountingSink::supporting(&[
            CommandKind::Patrol,
            CommandKind::Move,
            CommandKind::Patrol,
        ]);
        let dispatcher = Dispatcher::new(sink, Duration::from_secs(5));

        assert_eq!(
            dispatcher.supported(),
            &[CommandKind::Move, CommandKind::Patrol]
        );
        assert!(dispatcher.supports(CommandKind::Move));
        assert!(!dispatcher.supports(CommandKind::Support));
    }

    struct NoopSink;
    impl CommandSink for NoopSink {
        fn supported(&self) -> &[CommandKind] {
            CommandKind::ALL
        }
        fn dispatch(&self, _id: CommandId, _command: &Command) {}
    }

    /// Notifies a test of the [`CommandId`] a command was dispatched under,
    /// so the test can drive [`Dispatcher::complete`]/`cancel_all` for it
    /// concurrently with the still-pending `send`.
    struct NotifyingSink {
        id_tx: Mutex<Option<oneshot::Sender<CommandId>>>,
    }
    impl CommandSink for NotifyingSink {
        fn supported(&self) -> &[CommandKind] {
            CommandKind::ALL
        }
        fn dispatch(&self, id: CommandId, _command: &Command) {
            if let Some(tx) = self.id_tx.lock().take() {
                let _ = tx.send(id);
            }
        }
    }

    /// Acknowledges every command synchronously, from inside `dispatch()`
    /// itself -- the scenario that deadlocked before `pending` became a
    /// `ReentrantMutex`: `complete()` needs the same lock `send()` was
    /// still holding while calling this.
    struct SynchronousAckSink {
        dispatcher: std::sync::OnceLock<std::sync::Weak<Dispatcher>>,
    }
    impl CommandSink for SynchronousAckSink {
        fn supported(&self) -> &[CommandKind] {
            CommandKind::ALL
        }
        fn dispatch(&self, id: CommandId, _command: &Command) {
            if let Some(dispatcher) = self.dispatcher.get().and_then(std::sync::Weak::upgrade) {
                dispatcher.complete(id, CommandOutcome::Success);
            }
        }
    }

    #[tokio::test]
    async fn send_does_not_deadlock_on_a_synchronously_acking_sink() {
        let sink = Arc::new(SynchronousAckSink {
            dispatcher: std::sync::OnceLock::new(),
        });
        let dispatcher = Arc::new(Dispatcher::new(sink.clone(), Duration::from_secs(5)));
        let _ = sink.dispatcher.set(Arc::downgrade(&dispatcher));

        // A generous, test-only timeout distinct from the Dispatcher's own:
        // if the reentrant lock regresses, this fails the test instead of
        // hanging the whole suite.
        match tokio::time::timeout(Duration::from_secs(2), dispatcher.send(move_command("g1")))
            .await
        {
            Ok(outcome) => assert_eq!(outcome, CommandOutcome::Success),
            Err(_) => panic!("send() deadlocked (or took far too long) on a synchronous ack"),
        }
    }

    #[tokio::test]
    async fn send_resolves_on_complete() {
        let (id_tx, id_rx) = oneshot::channel();
        let sink = Arc::new(NotifyingSink {
            id_tx: Mutex::new(Some(id_tx)),
        });
        let dispatcher = Dispatcher::new(sink, Duration::from_secs(5));

        let (outcome, acked) = tokio::join!(dispatcher.send(move_command("g1")), async {
            match id_rx.await {
                Ok(id) => dispatcher.complete(id, CommandOutcome::Success),
                Err(_) => false,
            }
        });

        assert!(acked);
        assert_eq!(outcome, CommandOutcome::Success);
    }

    #[tokio::test]
    async fn send_times_out_without_ack() {
        tokio::time::pause();
        let dispatcher = Dispatcher::new(Arc::new(NoopSink), Duration::from_millis(20));
        let outcome = dispatcher.send(move_command("g1")).await;
        assert_eq!(outcome, CommandOutcome::Failure("timeout".to_string()));
    }

    #[tokio::test]
    async fn cancel_all_fails_pending_commands() {
        let (id_tx, id_rx) = oneshot::channel();
        let sink = Arc::new(NotifyingSink {
            id_tx: Mutex::new(Some(id_tx)),
        });
        let dispatcher = Dispatcher::new(sink, Duration::from_secs(5));

        let (outcome, _) = tokio::join!(dispatcher.send(move_command("g1")), async {
            let _ = id_rx.await;
            dispatcher.cancel_all();
        });

        assert_eq!(outcome, CommandOutcome::Failure("cancelled".to_string()));
    }

    #[test]
    fn complete_unknown_id_returns_false() {
        let dispatcher = Dispatcher::new(Arc::new(NoopSink), Duration::from_secs(5));
        assert!(!dispatcher.complete(CommandId(0), CommandOutcome::Success));
    }

    #[tokio::test]
    async fn send_removes_pending_entry_if_dropped_before_completion() {
        let (id_tx, id_rx) = oneshot::channel();
        let sink = Arc::new(NotifyingSink {
            id_tx: Mutex::new(Some(id_tx)),
        });
        let dispatcher = Arc::new(Dispatcher::new(sink, Duration::from_secs(5)));

        let d = dispatcher.clone();
        let handle = tokio::spawn(async move { d.send(move_command("g1")).await });
        // Wait for dispatch() to run, so we know the entry was inserted
        // before we cancel the future that's awaiting its ack.
        if id_rx.await.is_err() {
            panic!("sink was never invoked");
        }
        assert_eq!(dispatcher.pending.lock().borrow().len(), 1);

        handle.abort();
        let _ = handle.await;
        assert_eq!(dispatcher.pending.lock().borrow().len(), 0);
    }

    #[tokio::test]
    async fn complete_is_not_reusable_after_first_ack() {
        let (id_tx, id_rx) = oneshot::channel();
        let sink = Arc::new(NotifyingSink {
            id_tx: Mutex::new(Some(id_tx)),
        });
        let dispatcher = Arc::new(Dispatcher::new(sink, Duration::from_secs(5)));

        let d = dispatcher.clone();
        let send = tokio::spawn(async move { d.send(move_command("g1")).await });
        let id = match id_rx.await {
            Ok(id) => id,
            Err(_) => panic!("sink was never invoked"),
        };

        assert!(dispatcher.complete(id, CommandOutcome::Success));
        assert!(!dispatcher.complete(id, CommandOutcome::Success));

        match send.await {
            Ok(outcome) => assert_eq!(outcome, CommandOutcome::Success),
            Err(err) => panic!("send task panicked: {err}"),
        }
    }
}
