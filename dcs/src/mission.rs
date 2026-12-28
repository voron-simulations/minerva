//! What the adapter knows about the running mission: which groups exist, what
//! they were told to do, and the orders being carried out in the current tick.
//! Everything here runs on the simulation thread.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Instant;

use minerva_server::{CommandId, CommandOutcome, Dispatcher, GroupId, StateCache, Target};

use crate::budget::Budget;
use crate::model::{Category, GroupSnapshot, Planar};
use crate::queue::{Order, OrderKind, OrderQueue, Queued, RouteOrder};
use crate::route::{Progress, Route, Waypoint};
use crate::tasks::{self, AirPoint, Aircraft, Step};

/// DCS can crash when a group is given a task right after it spawned.
const SETTLING_TIME: f64 = 2.0;

/// The least height above the ground at a target the client gave no altitude for.
const MIN_FLIGHT_HEIGHT: f64 = 300.0;

/// The most waypoints an order may have. Every one costs time in the tick that
/// carries the order out, and again in every sweep until it is reached.
pub const MAX_WAYPOINTS: usize = 100;

/// The least seconds between two laps of a patrol, however short it is.
const MIN_LAP_TIME: f64 = 10.0;

const OUTCOME_UNKNOWN: &str = "outcome unknown";

struct Tracked {
    /// The key for `Group.getByName`; the id is this made valid UTF-8.
    name: Vec<u8>,
    /// Mission time at which the group first showed up. It spawned before that,
    /// so waiting from here on is always long enough.
    first_seen: f64,
    /// Number of the last sweep that came across the group.
    seen_in: u64,
    route: Option<Route>,
}

/// What a sweep found out about one group.
#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    Group(GroupSnapshot),
    /// The group is there but something about it could not be made sense of. It
    /// keeps the state it had.
    Unreadable(GroupId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// The client may be told of a timeout soon after `deadline`.
    Client { id: CommandId, deadline: Instant },
    /// The next lap of a looped patrol. Nobody waits for an answer.
    Lap,
}

enum Stage {
    /// Not yet turned into tasks, so the engine has seen nothing of it.
    Waiting(OrderKind),
    /// Turned into tasks that are still in our hands. `route` is what the group
    /// follows once it has them.
    Planned { route: Option<Route> },
    /// Lua was given the tasks.
    HandedOver { route: Option<Route> },
}

struct Ticket {
    origin: Origin,
    group: GroupId,
    stage: Stage,
}

/// An order for Lua to look into: it reads the named group and the terrain
/// height at `points`, and comes back with both through [`Mission::plan`].
#[derive(Debug, Clone, PartialEq)]
pub struct Assignment {
    pub ticket: u64,
    pub group: Vec<u8>,
    pub points: Vec<Planar>,
}

pub struct Mission {
    /// Unix time of midnight on the mission's date, which DCS's clock counts from.
    midnight: i64,
    now: f64,
    groups: HashMap<GroupId, Tracked>,
    /// Groups no longer in the mission that clients still have to be told about.
    vanished: BTreeSet<GroupId>,
    /// Groups waiting for the next lap of their patrol, and from when on they can
    /// have it.
    due: BTreeMap<GroupId, f64>,
    tickets: HashMap<u64, Ticket>,
    next_ticket: u64,
    sweep: u64,
    budget: Budget,
}

impl Mission {
    pub fn new(midnight: i64) -> Self {
        Self {
            midnight,
            now: 0.0,
            groups: HashMap::new(),
            vanished: BTreeSet::new(),
            due: BTreeMap::new(),
            tickets: HashMap::new(),
            next_ticket: 0,
            sweep: 0,
            budget: Budget::default(),
        }
    }

    /// Unix time for DCS's seconds since midnight, which go on past 86400.
    pub fn unix_time(&self, abs_time: f64) -> i64 {
        // Both saturate, should the clock ever read infinity.
        self.midnight.saturating_add(abs_time as i64)
    }

    /// Starts a sweep over `items` groups and airbases.
    pub fn begin_sweep(&mut self, items: usize) {
        self.sweep += 1;
        self.budget.set_items(items);
    }

    /// Forgets the groups the sweep did not come across.
    pub fn end_sweep(&mut self) {
        let vanished: Vec<_> = self
            .groups
            .iter()
            .filter(|(_, tracked)| tracked.seen_in != self.sweep)
            .map(|(id, _)| id.clone())
            .collect();
        for id in vanished {
            self.forget(id);
        }
    }

    fn forget(&mut self, id: GroupId) {
        if self.groups.remove(&id).is_some() {
            self.due.remove(&id);
            self.vanished.insert(id);
        }
    }

    /// Publishes freshly read groups and, as far as the burst limit leaves room,
    /// removals. `items` is how many groups and airbases Lua looked at for this,
    /// and `elapsed` what that took, in seconds.
    pub fn update(
        &mut self,
        cache: &StateCache,
        batch: &[Reading],
        items: usize,
        elapsed: f64,
    ) -> Result<(), String> {
        let room = self.budget.room();
        if batch.len() > room {
            return Err(format!(
                "{} groups in one tick, at most {room} are allowed now",
                batch.len()
            ));
        }
        let started = Instant::now();
        for reading in batch {
            match reading {
                Reading::Group(snapshot) => self.publish(cache, snapshot),
                Reading::Unreadable(id) => {
                    if let Some(tracked) = self.groups.get_mut(id) {
                        tracked.seen_in = self.sweep;
                    }
                }
            }
        }
        self.budget.touch(batch.len());
        for _ in 0..self.budget.room() {
            let Some(id) = self.vanished.pop_first() else {
                break;
            };
            cache.remove_group(&id);
            self.budget.touch(1);
        }
        self.budget
            .record(items, elapsed + started.elapsed().as_secs_f64());
        Ok(())
    }

    fn publish(&mut self, cache: &StateCache, snapshot: &GroupSnapshot) {
        let id = snapshot.id();
        let Some(leader) = snapshot.leader() else {
            // Destroyed since the roster was taken, or not activated yet.
            self.forget(id);
            return;
        };
        self.vanished.remove(&id);
        let now = self.now;
        let tracked = self.groups.entry(id.clone()).or_insert_with(|| Tracked {
            name: snapshot.name.clone(),
            first_seen: now,
            seen_in: 0,
            route: None,
        });
        tracked.seen_in = self.sweep;
        if let Some(route) = &mut tracked.route {
            match route.observe(leader.position.planar()) {
                Progress::Underway => {}
                Progress::LapDone => {
                    let from = route.ordered_at() + MIN_LAP_TIME;
                    self.due.insert(id, from);
                }
                Progress::Arrived => tracked.route = None,
            }
        }
        let (group, units) = snapshot.report(tracked.route.as_ref());
        cache.upsert_group_with_units(group, units);
    }

    /// Takes note that units spawned under this group's name. If the name was in
    /// use before, this is another group that knows nothing of earlier orders.
    pub fn born(&mut self, id: &GroupId) {
        if let Some(tracked) = self.groups.get_mut(id) {
            tracked.first_seen = self.now;
            tracked.route = None;
            self.due.remove(id);
        }
    }

    /// Starts a tick at mission time `now` and real time `clock`, both in seconds,
    /// with at most `max` orders to carry out.
    pub fn poll(
        &mut self,
        queue: &OrderQueue,
        dispatcher: &Dispatcher,
        max: usize,
        now: f64,
        clock: f64,
    ) -> Vec<Assignment> {
        self.now = now;
        self.budget.start_tick(clock);
        // Lua settles every ticket within its tick. One left over means that it
        // failed halfway, and nobody can tell where.
        let abandoned: Vec<_> = self.tickets.drain().map(|(_, ticket)| ticket).collect();
        for ticket in abandoned {
            let reason = format!("the adapter failed: {OUTCOME_UNKNOWN}");
            self.fail(dispatcher, ticket, &reason);
        }

        // Before the clients' orders, which are newer and have to win. They get
        // at least half of the room, since theirs expire.
        let ready: Vec<_> = self
            .due
            .iter()
            .filter(|(_, from)| **from <= now)
            .map(|(group, _)| group.clone())
            .take(max / 2)
            .collect();
        let laps: Vec<_> = ready
            .into_iter()
            .filter_map(|group| {
                self.due.remove(&group);
                let order = self.groups.get(&group)?.route.as_ref()?.order().clone();
                let kind = OrderKind::Route(order);
                Some((Origin::Lap, Order { group, kind }))
            })
            .collect();
        let room = max.saturating_sub(laps.len());
        let clients = queue.pop(room, Instant::now()).into_iter().map(|queued| {
            let Queued {
                id,
                order,
                deadline,
            } = queued;
            (Origin::Client { id, deadline }, order)
        });

        laps.into_iter()
            .chain(clients)
            .filter_map(|(origin, order)| self.assign(dispatcher, origin, order))
            .collect()
    }

    fn assign(
        &mut self,
        dispatcher: &Dispatcher,
        origin: Origin,
        order: Order,
    ) -> Option<Assignment> {
        let ticket = Ticket {
            origin,
            group: order.group,
            stage: Stage::Waiting(order.kind),
        };
        let Some(tracked) = self.groups.get(&ticket.group) else {
            self.fail(dispatcher, ticket, GONE);
            return None;
        };
        let points: Vec<_> = match &ticket.stage {
            Stage::Waiting(OrderKind::Route(route)) => route.targets.iter().map(planar).collect(),
            _ => Vec::new(),
        };
        if points.len() > MAX_WAYPOINTS {
            let reason = format!(
                "{} waypoints are too many, at most {MAX_WAYPOINTS} are possible",
                points.len()
            );
            self.fail(dispatcher, ticket, &reason);
            return None;
        }
        let assignment = Assignment {
            ticket: self.next_ticket,
            group: tracked.name.clone(),
            points,
        };
        self.next_ticket += 1;
        self.tickets.insert(assignment.ticket, ticket);
        Some(assignment)
    }

    /// Turns an order into calls on the group's controller, given the group as it
    /// is now (`None` if it no longer exists) and the terrain height at each of
    /// the assignment's points. `None` if the order was refused, which settles it.
    /// Lua may only have the result after [`Mission::hand_over`].
    pub fn plan(
        &mut self,
        dispatcher: &Dispatcher,
        ticket: u64,
        group: Option<&GroupSnapshot>,
        heights: &[f64],
    ) -> Option<Vec<Step>> {
        let mut entry = self.tickets.remove(&ticket)?;
        let planned = match &entry.stage {
            Stage::Waiting(order) => {
                let age = self
                    .groups
                    .get(&entry.group)
                    .map_or(0.0, |tracked| self.now - tracked.first_seen);
                plan_order(order, group, heights, age, self.now)
            }
            Stage::Planned { .. } => Err("planned twice".to_string()),
            Stage::HandedOver { .. } => Err(format!("planned twice: {OUTCOME_UNKNOWN}")),
        };
        match planned {
            Ok((steps, route)) => {
                entry.stage = Stage::Planned { route };
                self.tickets.insert(ticket, entry);
                Some(steps)
            }
            Err(reason) => {
                self.fail(dispatcher, entry, &reason);
                None
            }
        }
    }

    /// Last check before Lua gets the tasks of a planned order: whether there is
    /// still time to carry it out. The orders ahead of it in this tick may have
    /// used it up. `false` settles the order.
    pub fn hand_over(&mut self, dispatcher: &Dispatcher, ticket: u64, now: Instant) -> bool {
        let Some(mut entry) = self.tickets.remove(&ticket) else {
            return false;
        };
        let expired = matches!(entry.origin, Origin::Client { deadline, .. } if deadline <= now);
        match entry.stage {
            Stage::Planned { route } if !expired => {
                entry.stage = Stage::HandedOver { route };
                self.tickets.insert(ticket, entry);
                true
            }
            stage => {
                let entry = Ticket { stage, ..entry };
                self.fail(dispatcher, entry, "the order expired before its turn came");
                false
            }
        }
    }

    /// Settles an order: `Err` says why it could not be carried out. Returns
    /// whether the ticket was still open.
    pub fn ack(&mut self, dispatcher: &Dispatcher, ticket: u64, result: Result<(), &str>) -> bool {
        let Some(entry) = self.tickets.remove(&ticket) else {
            return false;
        };
        match (result, entry.stage) {
            (Ok(()), Stage::HandedOver { route }) => {
                self.due.remove(&entry.group);
                if let Some(tracked) = self.groups.get_mut(&entry.group) {
                    tracked.route = route;
                }
                if let Origin::Client { id, .. } = entry.origin {
                    dispatcher.complete(id, CommandOutcome::Success);
                }
            }
            (result, stage) => {
                let reason = result.err().unwrap_or("no task was handed over");
                // The engine may have acted on some of it before it raised the error.
                let reason = match stage {
                    Stage::HandedOver { .. } => format!("{reason}: {OUTCOME_UNKNOWN}"),
                    Stage::Waiting(_) | Stage::Planned { .. } => reason.to_string(),
                };
                let entry = Ticket { stage, ..entry };
                self.fail(dispatcher, entry, &reason);
            }
        }
        true
    }

    /// How many groups and airbases Lua may read in this tick.
    pub fn slice(&self) -> usize {
        self.budget.slice()
    }

    fn fail(&mut self, dispatcher: &Dispatcher, ticket: Ticket, reason: &str) {
        match ticket.origin {
            // The group goes on with what it was doing.
            Origin::Client { id, .. } => {
                dispatcher.complete(id, CommandOutcome::Failure(reason.to_string()));
            }
            // It has finished its last lap and got no further one.
            Origin::Lap => {
                if let Some(tracked) = self.groups.get_mut(&ticket.group) {
                    tracked.route = None;
                }
            }
        }
    }
}

const GONE: &str = "the group is gone";

fn planar(target: &Target) -> Planar {
    Planar {
        east: target.x(),
        north: target.y(),
    }
}

/// How close to a waypoint counts as there. Generous, since a group is looked at
/// once a second and turns early.
fn arrival_radius(category: Category) -> f64 {
    match category {
        Category::Airplane => 3_000.0,
        Category::Helicopter => 500.0,
        Category::Ship => 500.0,
        Category::Ground | Category::Train => 100.0,
    }
}

/// The largest distance of any target from the first. What a loop needs is to
/// take the group out of reach of where it turns around.
fn span(targets: &[Target]) -> f64 {
    let Some(first) = targets.first().map(planar) else {
        return 0.0;
    };
    targets
        .iter()
        .map(|target| planar(target).distance(first))
        .fold(0.0, f64::max)
}

type Plan = (Vec<Step>, Option<Route>);

/// Decides whether and how a group can carry out an order. `Err` is the reason
/// to tell the client.
fn plan_order(
    order: &OrderKind,
    group: Option<&GroupSnapshot>,
    heights: &[f64],
    age: f64,
    now: f64,
) -> Result<Plan, String> {
    let group = group.ok_or(GONE)?;
    let leader = group.leader().ok_or(GONE)?;
    if group.has_player() {
        return Err("a player is in the group".to_string());
    }
    if age < SETTLING_TIME {
        return Err(format!(
            "the group appeared less than {SETTLING_TIME} s ago, try again"
        ));
    }
    let here = leader.position.planar();
    let position = AirPoint {
        at: here,
        altitude: leader.position.y,
    };

    let radius = arrival_radius(group.category);
    if let OrderKind::Route(route) = order
        && route.looped
        && route.targets.len() > 1
        && span(&route.targets) <= radius
    {
        return Err(format!(
            "the waypoints of a looped patrol have to be more than {radius} m apart for this group"
        ));
    }

    let (steps, waypoints) = match (order, group.category) {
        (_, Category::Train) => return Err("trains take no orders".to_string()),
        (OrderKind::Stop, Category::Ground) => (tasks::ground_stop(), None),
        (OrderKind::Stop, Category::Ship) => (tasks::ship_stop(here), None),
        (OrderKind::Stop, _) if !leader.in_air => (tasks::parked_stop(), None),
        (OrderKind::Route(_), Category::Airplane | Category::Helicopter) if !leader.in_air => {
            return Err("the aircraft is on the ground and can only be sent off in flight".into());
        }
        (OrderKind::Stop, Category::Airplane) => (tasks::air_stop(Aircraft::Plane, position), None),
        (OrderKind::Stop, Category::Helicopter) => {
            (tasks::air_stop(Aircraft::Helicopter, position), None)
        }
        (OrderKind::Route(route), Category::Ground) => {
            let to: Vec<_> = route.targets.iter().map(planar).collect();
            let waypoints = to
                .iter()
                .enumerate()
                .map(|(i, &at)| Waypoint {
                    at,
                    altitude: heights.get(i).copied().unwrap_or_default(),
                })
                .collect();
            (tasks::ground_route(here, &to), Some((route, waypoints)))
        }
        (OrderKind::Route(route), Category::Ship) => {
            let to: Vec<_> = route.targets.iter().map(planar).collect();
            let waypoints = to
                .iter()
                .map(|&at| Waypoint { at, altitude: 0.0 })
                .collect();
            (tasks::ship_route(here, &to), Some((route, waypoints)))
        }
        (OrderKind::Route(route), Category::Airplane) => {
            fly(Aircraft::Plane, position, route, heights)?
        }
        (OrderKind::Route(route), Category::Helicopter) => {
            fly(Aircraft::Helicopter, position, route, heights)?
        }
    };
    let route =
        waypoints.map(|(route, waypoints)| Route::new(route.clone(), waypoints, here, radius, now));
    Ok((steps, route))
}

type Flight<'a> = (Vec<Step>, Option<(&'a RouteOrder, Vec<Waypoint>)>);

fn fly<'a>(
    aircraft: Aircraft,
    from: AirPoint,
    route: &'a RouteOrder,
    heights: &[f64],
) -> Result<Flight<'a>, String> {
    let to = route
        .targets
        .iter()
        .enumerate()
        .map(|(i, target)| {
            let altitude = match (target.z(), heights.get(i)) {
                (Some(exact), _) => exact,
                (None, Some(&ground)) => cruise_altitude(from.altitude, ground),
                (None, None) => return Err("no terrain height at the target".to_string()),
            };
            Ok(AirPoint {
                at: planar(target),
                altitude,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let waypoints = to
        .iter()
        .map(|point| Waypoint {
            at: point.at,
            altitude: point.altitude,
        })
        .collect();
    let steps = tasks::air_route(aircraft, from, &to);
    Ok((steps, Some((route, waypoints))))
}

/// The current altitude, unless that is too low over the target. A height below
/// sea level counts as 0, in case DCS reports the sea floor.
fn cruise_altitude(current: f64, ground: f64) -> f64 {
    current.max(ground.max(0.0) + MIN_FLIGHT_HEIGHT)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use minerva_server::Command;

    use super::*;
    use crate::budget::MAX_PER_TICK;
    use crate::model::tests::{group, unit};
    use crate::model::{UnitSnapshot, Vec3};

    fn target(x: f64, y: f64, z: Option<f64>) -> Target {
        match Target::new(x, y, z) {
            Some(target) => target,
            None => panic!("finite"),
        }
    }

    fn move_to(z: Option<f64>) -> OrderKind {
        OrderKind::Route(RouteOrder {
            targets: vec![target(5_000.0, 6_000.0, z)],
            looped: false,
        })
    }

    fn flying(altitude: f64) -> UnitSnapshot {
        UnitSnapshot {
            position: Vec3 {
                y: altitude,
                ..Vec3::default()
            },
            in_air: true,
            ..unit("u")
        }
    }

    fn altitudes(plan: Result<Plan, String>) -> Vec<f64> {
        match plan {
            Ok((_, Some(route))) => route.remaining().iter().map(|w| w.altitude).collect(),
            Ok(_) => panic!("no route"),
            Err(err) => panic!("{err}"),
        }
    }

    fn refusal(plan: Result<Plan, String>) -> String {
        match plan {
            Ok(_) => panic!("must be refused"),
            Err(reason) => reason,
        }
    }

    #[test]
    fn flies_at_its_altitude_but_clears_the_target() {
        let plane = |altitude| group(Category::Airplane, vec![flying(altitude)]);
        let plan = |altitude, z, ground| {
            plan_order(&move_to(z), Some(&plane(altitude)), &[ground], 10.0, 0.0)
        };
        assert_eq!(altitudes(plan(5_000.0, None, 100.0)), [5_000.0]);
        assert_eq!(altitudes(plan(500.0, None, 2_000.0)), [2_300.0]);
        assert_eq!(altitudes(plan(100.0, None, -50.0)), [300.0]);
        // An altitude the client gave is exact, whatever the terrain.
        assert_eq!(altitudes(plan(5_000.0, Some(50.0), 2_000.0)), [50.0]);
    }

    #[test]
    fn refuses_to_fly_somewhere_without_knowing_the_terrain() {
        let plane = group(Category::Airplane, vec![flying(1_000.0)]);
        let reason = refusal(plan_order(&move_to(None), Some(&plane), &[], 10.0, 0.0));
        assert!(reason.contains("terrain"), "{reason}");
    }

    #[test]
    fn refusals_name_the_reason() {
        let ground = group(Category::Ground, vec![unit("u")]);
        let player = group(
            Category::Ground,
            vec![UnitSnapshot {
                is_player: true,
                ..unit("u")
            }],
        );
        let empty = group(Category::Ground, Vec::new());
        let train = group(Category::Train, vec![unit("u")]);
        let parked = group(Category::Helicopter, vec![unit("u")]);
        let stop = OrderKind::Stop;
        let go = move_to(None);
        for (order, group, age, expected) in [
            (&stop, None, 10.0, "gone"),
            (&stop, Some(&empty), 10.0, "gone"),
            (&stop, Some(&player), 10.0, "player"),
            (&stop, Some(&ground), 1.9, "less than 2 s ago"),
            (&stop, Some(&train), 10.0, "trains"),
            (&go, Some(&parked), 10.0, "on the ground"),
        ] {
            let reason = refusal(plan_order(order, group, &[0.0], age, 0.0));
            assert!(reason.contains(expected), "{reason}");
        }
    }

    #[test]
    fn a_loop_has_to_lead_away_from_where_it_ends() {
        let plane = group(Category::Airplane, vec![flying(1_000.0)]);
        let patrol = |distance, looped| {
            let order = OrderKind::Route(RouteOrder {
                targets: vec![target(0.0, 0.0, None), target(distance, 0.0, None)],
                looped,
            });
            plan_order(&order, Some(&plane), &[0.0, 0.0], 10.0, 0.0)
        };
        assert!(refusal(patrol(1_400.0, true)).contains("3000 m apart"));
        assert!(patrol(1_400.0, false).is_ok());
        assert!(patrol(3_100.0, true).is_ok());
    }

    struct Rig {
        cache: StateCache,
        queue: Arc<OrderQueue>,
        dispatcher: Arc<Dispatcher>,
        mission: Mission,
    }

    /// A mission with one ground group, "Alpha", old enough to take orders.
    fn rig() -> Rig {
        let timeout = Duration::from_secs(5);
        let queue = Arc::new(OrderQueue::new(timeout));
        let mut rig = Rig {
            cache: StateCache::new(),
            dispatcher: Arc::new(Dispatcher::new(queue.clone(), timeout)),
            queue,
            mission: Mission::new(0),
        };
        rig.mission.begin_sweep(1);
        observe(&mut rig, 0.0);
        rig.mission.now = 10.0;
        rig
    }

    fn alpha(east: f64) -> GroupSnapshot {
        let position = Vec3 {
            z: east,
            ..Vec3::default()
        };
        group(
            Category::Ground,
            vec![UnitSnapshot {
                position,
                ..unit("u")
            }],
        )
    }

    fn observe(rig: &mut Rig, east: f64) {
        if let Err(err) = rig
            .mission
            .update(&rig.cache, &[Reading::Group(alpha(east))], 1, 0.0)
        {
            panic!("{err}");
        }
    }

    /// Long enough after the last for a lap to be allowed.
    fn poll(rig: &mut Rig) -> Vec<Assignment> {
        let now = rig.mission.now + MIN_LAP_TIME;
        poll_at(rig, now)
    }

    fn poll_at(rig: &mut Rig, now: f64) -> Vec<Assignment> {
        // Real time goes along with mission time.
        rig.mission.poll(&rig.queue, &rig.dispatcher, 8, now, now)
    }

    /// A sweep that comes across nothing.
    fn empty_sweep(rig: &mut Rig) {
        rig.mission.begin_sweep(0);
        rig.mission.end_sweep();
    }

    fn order(rig: &Rig, kind: OrderKind) {
        let order = Order {
            group: "Alpha".into(),
            kind,
        };
        rig.queue.push(CommandId::from(7), order, Instant::now());
    }

    fn has_task(rig: &Rig) -> bool {
        rig.cache
            .get_group(&"Alpha".into())
            .is_some_and(|group| group.has_task)
    }

    fn patrol() -> OrderKind {
        OrderKind::Route(RouteOrder {
            targets: vec![target(1_000.0, 0.0, None), target(2_000.0, 0.0, None)],
            looped: true,
        })
    }

    /// Runs one assignment to its successful end.
    fn carry_out(rig: &mut Rig, assignment: &Assignment, east: f64) {
        let heights = vec![0.0; assignment.points.len()];
        let ticket = assignment.ticket;
        let steps = rig
            .mission
            .plan(&rig.dispatcher, ticket, Some(&alpha(east)), &heights);
        assert!(steps.is_some());
        let mission = &mut rig.mission;
        assert!(mission.hand_over(&rig.dispatcher, ticket, Instant::now()));
        assert!(mission.ack(&rig.dispatcher, ticket, Ok(())));
    }

    #[test]
    fn a_looped_patrol_is_ordered_again_at_its_end() {
        let mut rig = rig();
        order(&rig, patrol());
        let first = poll(&mut rig);
        assert_eq!(first[0].points.len(), 2);
        carry_out(&mut rig, &first[0], 0.0);
        observe(&mut rig, 1_000.0);
        assert!(has_task(&rig));
        assert!(poll(&mut rig).is_empty());

        observe(&mut rig, 2_000.0);
        let lap = poll(&mut rig);
        assert_eq!(lap.len(), 1);
        assert_eq!(lap[0].points, first[0].points);
        carry_out(&mut rig, &lap[0], 2_000.0);
        observe(&mut rig, 2_000.0);
        assert!(has_task(&rig));
    }

    #[test]
    fn a_lap_that_is_refused_ends_the_patrol() {
        let mut rig = rig();
        order(&rig, patrol());
        let first = poll(&mut rig);
        carry_out(&mut rig, &first[0], 0.0);
        observe(&mut rig, 2_000.0);
        let lap = poll(&mut rig);
        let steps = rig.mission.plan(&rig.dispatcher, lap[0].ticket, None, &[]);
        assert!(steps.is_none());
        observe(&mut rig, 2_000.0);
        assert!(!has_task(&rig));
    }

    #[test]
    fn a_new_order_replaces_a_patrol_whose_lap_is_due() {
        let mut rig = rig();
        order(&rig, patrol());
        let first = poll(&mut rig);
        carry_out(&mut rig, &first[0], 0.0);
        observe(&mut rig, 2_000.0);
        order(&rig, OrderKind::Stop);
        let both = poll(&mut rig);
        // The lap comes first, so that the client's order is the one that stays.
        assert_eq!([both[0].points.len(), both[1].points.len()], [2, 0]);
        for assignment in &both {
            carry_out(&mut rig, assignment, 2_000.0);
        }
        observe(&mut rig, 2_000.0);
        assert!(!has_task(&rig));
        assert!(poll(&mut rig).is_empty());
    }

    #[test]
    fn a_respawned_group_knows_nothing_of_earlier_orders() {
        let mut rig = rig();
        order(&rig, patrol());
        let first = poll(&mut rig);
        carry_out(&mut rig, &first[0], 0.0);
        rig.mission.born(&"Alpha".into());
        rig.mission.born(&"Unheard of".into());
        observe(&mut rig, 2_000.0);
        assert!(!has_task(&rig));
        order(&rig, OrderKind::Stop);
        let soon = rig.mission.now + 1.0;
        let stop = poll_at(&mut rig, soon);
        let steps = rig
            .mission
            .plan(&rig.dispatcher, stop[0].ticket, Some(&alpha(0.0)), &[]);
        assert!(steps.is_none(), "it has only just spawned");
    }

    #[test]
    fn a_vanished_group_is_removed_and_refused() {
        let mut rig = rig();
        empty_sweep(&mut rig);
        order(&rig, OrderKind::Stop);
        assert!(poll(&mut rig).is_empty());
        assert!(rig.cache.has_group(&"Alpha".into()));
        assert!(rig.mission.update(&rig.cache, &[], 0, 0.0).is_ok());
        assert!(!rig.cache.has_group(&"Alpha".into()));
    }

    #[test]
    fn a_group_that_comes_back_is_not_removed_after_all() {
        let mut rig = rig();
        empty_sweep(&mut rig);
        observe(&mut rig, 0.0);
        assert!(rig.cache.has_group(&"Alpha".into()));
    }

    #[test]
    fn a_group_without_units_is_removed() {
        let mut rig = rig();
        let empty = Reading::Group(group(Category::Ground, Vec::new()));
        assert!(rig.mission.update(&rig.cache, &[empty], 1, 0.0).is_ok());
        assert!(!rig.cache.has_group(&"Alpha".into()));
    }

    #[test]
    fn a_batch_above_the_burst_limit_is_an_error() {
        let mut rig = rig();
        let batch = vec![Reading::Group(alpha(0.0)); MAX_PER_TICK + 1];
        assert!(rig.mission.update(&rig.cache, &batch, 1, 0.0).is_err());
    }

    #[test]
    fn a_group_that_cannot_be_read_stays() {
        let mut rig = rig();
        rig.mission.begin_sweep(1);
        let batch = [
            Reading::Unreadable("Alpha".into()),
            Reading::Unreadable("Never seen".into()),
        ];
        assert!(rig.mission.update(&rig.cache, &batch, 2, 0.0).is_ok());
        rig.mission.end_sweep();
        assert!(rig.mission.update(&rig.cache, &[], 0, 0.0).is_ok());
        assert!(rig.cache.has_group(&"Alpha".into()));
        assert_eq!(rig.cache.list_groups(None).len(), 1);
    }

    #[test]
    fn laps_keep_their_distance() {
        let mut rig = rig();
        order(&rig, patrol());
        let first = poll_at(&mut rig, 100.0);
        carry_out(&mut rig, &first[0], 0.0);
        observe(&mut rig, 2_000.0);
        assert!(poll_at(&mut rig, 109.0).is_empty());
        // Seen at the end once more while it waits.
        observe(&mut rig, 2_000.0);
        assert_eq!(poll_at(&mut rig, 110.0).len(), 1);
    }

    #[test]
    fn a_clock_that_reads_nonsense_does_not_overflow() {
        let mission = Mission::new(1);
        assert_eq!(mission.unix_time(f64::INFINITY), i64::MAX);
        assert_eq!(mission.unix_time(f64::NAN), 1);
    }

    /// Sends a Stop, lets `act` handle its ticket and returns what the client hears.
    async fn outcome_of(act: impl FnOnce(&mut Rig, u64)) -> CommandOutcome {
        let mut rig = rig();
        let dispatcher = rig.dispatcher.clone();
        let sent = tokio::spawn(async move {
            let group_id = "Alpha".into();
            dispatcher.send(Command::Stop { group_id }).await
        });
        // Single-threaded: runs the task up to where it waits for the answer.
        tokio::task::yield_now().await;
        let ticket = poll(&mut rig)[0].ticket;
        act(&mut rig, ticket);
        match sent.await {
            Ok(outcome) => outcome,
            Err(err) => panic!("{err}"),
        }
    }

    fn hand_over(rig: &mut Rig, ticket: u64) {
        let steps = rig
            .mission
            .plan(&rig.dispatcher, ticket, Some(&alpha(0.0)), &[]);
        assert!(steps.is_some());
        assert!(
            rig.mission
                .hand_over(&rig.dispatcher, ticket, Instant::now())
        );
    }

    fn failure(reason: &str) -> CommandOutcome {
        CommandOutcome::Failure(reason.to_string())
    }

    #[tokio::test]
    async fn success_means_handed_over_without_an_error() {
        let outcome = outcome_of(|rig, ticket| {
            hand_over(rig, ticket);
            assert!(rig.mission.ack(&rig.dispatcher, ticket, Ok(())));
            assert!(!rig.mission.ack(&rig.dispatcher, ticket, Ok(())));
        });
        assert_eq!(outcome.await, CommandOutcome::Success);
    }

    #[tokio::test]
    async fn an_error_before_anything_was_handed_over_is_a_plain_failure() {
        let outcome = outcome_of(|rig, ticket| {
            assert!(rig.mission.ack(&rig.dispatcher, ticket, Err("cannot read")));
        });
        assert_eq!(outcome.await, failure("cannot read"));
        let outcome = outcome_of(|rig, ticket| {
            assert!(rig.mission.ack(&rig.dispatcher, ticket, Ok(())));
        });
        assert_eq!(outcome.await, failure("no task was handed over"));
    }

    #[tokio::test]
    async fn an_order_whose_time_ran_out_is_not_handed_over() {
        let outcome = outcome_of(|rig, ticket| {
            let stop = alpha(0.0);
            let steps = rig.mission.plan(&rig.dispatcher, ticket, Some(&stop), &[]);
            assert!(steps.is_some());
            // The dispatcher waits for 5 s, of which the last is kept in reserve.
            let late = Instant::now() + Duration::from_secs(4);
            assert!(!rig.mission.hand_over(&rig.dispatcher, ticket, late));
            assert!(!rig.mission.hand_over(&rig.dispatcher, ticket, late));
        });
        let expected = failure("the order expired before its turn came");
        assert_eq!(outcome.await, expected);
    }

    #[tokio::test]
    async fn an_error_after_planning_is_still_a_plain_failure() {
        let outcome = outcome_of(|rig, ticket| {
            let stop = alpha(0.0);
            rig.mission.plan(&rig.dispatcher, ticket, Some(&stop), &[]);
            assert!(rig.mission.ack(&rig.dispatcher, ticket, Err("too big")));
        });
        assert_eq!(outcome.await, failure("too big"));
    }

    #[tokio::test]
    async fn an_error_while_handing_over_leaves_the_outcome_unknown() {
        let outcome = outcome_of(|rig, ticket| {
            hand_over(rig, ticket);
            assert!(rig.mission.ack(&rig.dispatcher, ticket, Err("boom")));
        });
        assert_eq!(outcome.await, failure("boom: outcome unknown"));
    }

    #[tokio::test]
    async fn planning_twice_or_not_answering_at_all_is_a_failure() {
        let outcome = outcome_of(|rig, ticket| {
            hand_over(rig, ticket);
            let again = rig.mission.plan(&rig.dispatcher, ticket, None, &[]);
            assert!(again.is_none());
        });
        assert_eq!(outcome.await, failure("planned twice: outcome unknown"));
        let outcome = outcome_of(|rig, _| {
            assert!(poll(rig).is_empty());
        });
        assert_eq!(
            outcome.await,
            failure("the adapter failed: outcome unknown")
        );
    }
}
