//! What the server counts about itself, and the endpoint that reports it.
//!
//! Recording does not depend on whether the endpoint could be opened. It is a few atomic
//! operations, and all series whose labels are known beforehand are created up
//! front, so that no recording has to wait for one to be added.
//!
//! Labels are enums, never text from the simulation or a client: a group's name
//! can be a player's, and every new value is a new series for Prometheus to keep.

use std::fmt::{self, Write as _};
use std::hash::Hash;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use prometheus_client::collector::Collector;
use prometheus_client::encoding::{
    DescriptorEncoder, EncodeLabelSet, EncodeLabelValue, EncodeMetric, LabelValueEncoder,
};
use prometheus_client::metrics::MetricType;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::{Family, MetricConstructor};
use prometheus_client::metrics::gauge::{ConstGauge, Gauge};
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::metrics::info::Info;
use prometheus_client::registry::Registry;

use crate::commands::{CommandKind, Dispatcher};
use crate::state::StateCache;

pub use endpoint::{DEFAULT_METRICS_ADDR, MetricsEndpoint, resolve_metrics_addr};
pub(crate) use endpoint::{Limits, bind, serve};
pub(crate) use grpc::{
    Disconnect, GrpcMetrics, GrpcMetricsLayer, Stream, StreamMessage, Subscriber,
};

/// Declares an enum whose values are used as a metric label, with the text each
/// one gets.
#[macro_export]
macro_rules! label_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $($(#[$variant_meta:meta])* $variant:ident => $text:literal),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        $vis enum $name {
            $($(#[$variant_meta])* $variant),+
        }

        impl $name {
            $vis const ALL: &'static [Self] = &[$(Self::$variant),+];

            $vis fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }

        $crate::label_value!($name);
    };
}

/// Makes a type with an `as_str` usable as a label value.
#[macro_export]
macro_rules! label_value {
    ($name:ident) => {
        impl ::prometheus_client::encoding::EncodeLabelValue for $name {
            fn encode(
                &self,
                encoder: &mut ::prometheus_client::encoding::LabelValueEncoder,
            ) -> ::std::result::Result<(), ::std::fmt::Error> {
                ::prometheus_client::encoding::EncodeLabelValue::encode(&self.as_str(), encoder)
            }
        }
    };
}

// Below the macros, which are only visible to what comes after them.
mod endpoint;
mod grpc;

/// Creates the series for `labels` so that they are reported as 0 from the
/// start. Otherwise the first event of a kind goes unseen, as Prometheus has no
/// earlier value to compare it to.
pub fn with_series<S, M, C>(
    family: Family<S, M, C>,
    labels: impl IntoIterator<Item = S>,
) -> Family<S, M, C>
where
    S: Clone + Hash + Eq,
    C: MetricConstructor<M>,
{
    for label in labels {
        drop(family.get_or_create(&label));
    }
    family
}

/// What an adapter contributes to the metrics: who it is, and a registry with
/// the metrics of its own, to which the server adds the shared ones.
#[derive(Debug)]
pub struct AdapterMetrics {
    adapter: &'static str,
    version: &'static str,
    pub registry: Registry,
}

impl AdapterMetrics {
    /// `adapter` is the name in `SimulationInfo.engine`, `version` that of the
    /// adapter's crate.
    pub fn new(adapter: &'static str, version: &'static str) -> Self {
        Self {
            adapter,
            version,
            registry: Registry::default(),
        }
    }

    /// Adds everything the server records, for the endpoint to report.
    pub(crate) fn into_registry(
        self,
        state: Arc<StateCache>,
        dispatcher: &Dispatcher,
        grpc: &GrpcMetrics,
    ) -> Registry {
        let mut registry = self.registry;
        registry.register(
            "minerva_build",
            "Always 1. The adapter that runs the server and its version",
            Info::new([("adapter", self.adapter), ("version", self.version)]),
        );
        let started = Gauge::<f64, AtomicU64>::default();
        started.set(unix_seconds());
        registry.register(
            "minerva_server_start_time_seconds",
            "Unix time at which the Minerva server started, which can be long after the game did",
            started,
        );
        grpc.register(&mut registry);
        dispatcher.metrics().register(&mut registry);
        state.metrics().register(&mut registry);
        registry.register_collector(Box::new(Census(state)));
        registry
    }
}

fn unix_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

// --- state ---

label_enum! {
    /// A call an adapter makes on the [`StateCache`].
    pub(crate) enum EngineUpdate {
        GroupUpsert => "group_upsert",
        GroupRemoval => "group_removal",
        UnitUpsert => "unit_upsert",
        UnitRemoval => "unit_removal",
        SimulationInfo => "simulation_info",
        SimulationState => "simulation_state",
        Locations => "locations",
        Reset => "reset",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EncodeLabelSet)]
struct EngineUpdateLabels {
    kind: EngineUpdate,
}

pub(crate) struct StateMetrics {
    updates: Family<EngineUpdateLabels, Counter>,
    /// The counters in `updates`, in the order of the enum: looking one up in the
    /// family takes a lock and a hash, which shows in the time the game spends on
    /// an update.
    by_kind: [Counter; EngineUpdate::ALL.len()],
    last_update: Gauge<f64, AtomicU64>,
}

impl Default for StateMetrics {
    fn default() -> Self {
        let updates = Family::<EngineUpdateLabels, Counter>::default();
        let by_kind = std::array::from_fn(|index| {
            let kind = EngineUpdate::ALL[index];
            updates.get_or_create(&EngineUpdateLabels { kind }).clone()
        });
        Self {
            updates,
            by_kind,
            last_update: Gauge::default(),
        }
    }
}

impl StateMetrics {
    pub(crate) fn update_received(&self, kind: EngineUpdate) {
        self.by_kind[kind as usize].inc();
        self.last_update.set(unix_seconds());
    }

    fn register(&self, registry: &mut Registry) {
        registry.register(
            "minerva_engine_updates_received",
            "Updates the adapter made to the server's state, by kind, including those that changed nothing",
            self.updates.clone(),
        );
        registry.register(
            "minerva_state_last_update_timestamp_seconds",
            "Unix time of the adapter's latest update to the server's state, 0 before the first",
            self.last_update.clone(),
        );
    }
}

/// Counts groups and units when asked, rather than keeping counts up to date with
/// every write. See [`StateCache::census`] for what that costs.
struct Census(Arc<StateCache>);

impl fmt::Debug for Census {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Census")
    }
}

impl Collector for Census {
    fn encode(&self, mut encoder: DescriptorEncoder) -> fmt::Result {
        let census = self.0.census();

        let mut groups = encoder.encode_descriptor(
            "minerva_groups",
            "Groups the server holds, by side",
            None,
            MetricType::Gauge,
        )?;
        for (side, count) in census.groups() {
            let labels = [("side", ProtoName(side.as_str_name()))];
            ConstGauge::new(count).encode(groups.encode_family(&labels)?)?;
        }

        let mut units = encoder.encode_descriptor(
            "minerva_units",
            "Units the server holds, by side and category. A crewed vehicle is one unit",
            None,
            MetricType::Gauge,
        )?;
        for ((side, category), count) in census.units() {
            let labels = [
                ("side", ProtoName(side.as_str_name())),
                ("category", ProtoName(category.as_str_name())),
            ];
            ConstGauge::new(count).encode(units.encode_family(&labels)?)?;
        }
        Ok(())
    }
}

/// A value of a protocol enum as a label: `SIDE_BLUFOR` as `blufor`. Derived from
/// the contract's own names so that a value added there has a label at once.
#[derive(Debug)]
struct ProtoName(&'static str);

impl EncodeLabelValue for ProtoName {
    fn encode(&self, encoder: &mut LabelValueEncoder) -> fmt::Result {
        let name = ["SIDE_", "UNIT_CATEGORY_"]
            .iter()
            .find_map(|prefix| self.0.strip_prefix(prefix))
            .unwrap_or(self.0);
        encoder.write_str(&name.to_ascii_lowercase())
    }
}

// --- commands ---

label_enum! {
    /// How a command ended.
    pub(crate) enum CommandResult {
        Success => "success",
        /// Malformed: the client got `INVALID_ARGUMENT`.
        Invalid => "invalid",
        /// Of a kind the adapter does not support.
        Unsupported => "unsupported",
        /// Named a group or zone the server does not know.
        UnknownTarget => "unknown_target",
        /// Refused by the adapter.
        Failed => "failed",
        TimedOut => "timeout",
        Cancelled => "cancelled",
        /// The client went away before there was an outcome.
        Abandoned => "abandoned",
    }
}

impl CommandResult {
    /// Whether the time until this result says how fast the adapter answers. The
    /// server's own refusals take microseconds and would drown that out.
    fn is_from_adapter(self) -> bool {
        match self {
            Self::Success | Self::Failed | Self::TimedOut | Self::Cancelled => true,
            Self::Invalid | Self::Unsupported | Self::UnknownTarget | Self::Abandoned => false,
        }
    }
}

label_value!(CommandKind);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EncodeLabelSet)]
struct CommandLabels {
    kind: CommandKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EncodeLabelSet)]
struct CommandResultLabels {
    kind: CommandKind,
    result: CommandResult,
}

/// A frame of the game is about 20 ms, which is as fast as an adapter can answer,
/// and the default timeout is 5 s.
const COMMAND_SECONDS: [f64; 10] = [0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0];

fn command_histogram() -> Histogram {
    Histogram::new(COMMAND_SECONDS)
}

pub(crate) struct CommandMetrics {
    received: Family<CommandLabels, Counter>,
    completed: Family<CommandResultLabels, Counter>,
    duration: Family<CommandLabels, Histogram, fn() -> Histogram>,
    pending: Gauge,
}

impl Default for CommandMetrics {
    fn default() -> Self {
        let kinds = || CommandKind::ALL.iter().map(|&kind| CommandLabels { kind });
        let results = kinds().flat_map(|CommandLabels { kind }| {
            CommandResult::ALL
                .iter()
                .map(move |&result| CommandResultLabels { kind, result })
        });
        Self {
            received: with_series(Family::default(), kinds()),
            completed: with_series(Family::default(), results),
            duration: with_series(
                Family::new_with_constructor(command_histogram as fn() -> Histogram),
                kinds(),
            ),
            pending: Gauge::default(),
        }
    }
}

impl CommandMetrics {
    pub(crate) fn received(&self, kind: CommandKind) -> ReceivedCommand<'_> {
        self.received.get_or_create(&CommandLabels { kind }).inc();
        ReceivedCommand {
            metrics: self,
            kind,
            since: Instant::now(),
            result: CommandResult::Abandoned,
        }
    }

    /// Counts a command as waiting for the adapter until the result is dropped.
    pub(crate) fn pending(&self) -> PendingCommand<'_> {
        self.pending.inc();
        PendingCommand(&self.pending)
    }

    fn register(&self, registry: &mut Registry) {
        registry.register(
            "minerva_commands_received",
            "SendCommand requests, by kind of command. One without a command has no kind and is not counted",
            self.received.clone(),
        );
        registry.register(
            "minerva_commands_completed",
            "Commands that have a result, by kind and result",
            self.completed.clone(),
        );
        registry.register(
            "minerva_command_duration_seconds",
            "Time from receiving a command to its result, for those that were handed to the adapter",
            self.duration.clone(),
        );
        registry.register(
            "minerva_commands_pending",
            "Commands handed to the adapter that it has not answered yet",
            self.pending.clone(),
        );
    }
}

/// A command that was counted as received. Counts it as completed when dropped,
/// so that it has exactly one result, whatever way the request ends.
pub(crate) struct ReceivedCommand<'a> {
    metrics: &'a CommandMetrics,
    kind: CommandKind,
    since: Instant,
    result: CommandResult,
}

impl ReceivedCommand<'_> {
    pub(crate) fn complete(mut self, result: CommandResult) {
        self.result = result;
    }
}

impl Drop for ReceivedCommand<'_> {
    fn drop(&mut self) {
        let Self { kind, result, .. } = *self;
        let labels = CommandResultLabels { kind, result };
        self.metrics.completed.get_or_create(&labels).inc();
        if result.is_from_adapter() {
            let duration = self.metrics.duration.get_or_create(&CommandLabels { kind });
            duration.observe(self.since.elapsed().as_secs_f64());
        }
    }
}

pub(crate) struct PendingCommand<'a>(&'a Gauge);

impl Drop for PendingCommand<'_> {
    fn drop(&mut self) {
        self.0.dec();
    }
}

/// The value of a series as Prometheus would read it, `None` if there is none.
#[cfg(test)]
pub(crate) fn value_of(series: &str, register: impl FnOnce(&mut Registry)) -> Option<f64> {
    let mut registry = Registry::default();
    register(&mut registry);
    let mut text = String::new();
    prometheus_client::encoding::prometheus_text::encode(&mut text, &registry).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' '))
        .and_then(|value| value.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(metrics: &CommandMetrics, series: &str) -> Option<f64> {
        value_of(series, |registry| metrics.register(registry))
    }

    fn completed(metrics: &CommandMetrics, result: &str) -> Option<f64> {
        let series =
            format!("minerva_commands_completed_total{{kind=\"move\",result=\"{result}\"}}");
        value(metrics, &series)
    }

    fn timed(metrics: &CommandMetrics) -> Option<f64> {
        value(
            metrics,
            "minerva_command_duration_seconds_count{kind=\"move\"}",
        )
    }

    #[test]
    fn every_command_result_is_counted_and_only_the_adapters_are_timed() {
        for &result in CommandResult::ALL {
            let metrics = CommandMetrics::default();
            assert_eq!(completed(&metrics, result.as_str()), Some(0.0));
            metrics.received(CommandKind::Move).complete(result);
            assert_eq!(completed(&metrics, result.as_str()), Some(1.0));
            let from_adapter = ["success", "failed", "timeout", "cancelled"];
            let expected = f64::from(u8::from(from_adapter.contains(&result.as_str())));
            assert_eq!(timed(&metrics), Some(expected), "{result:?}");
        }
    }

    #[test]
    fn a_command_nobody_completed_was_abandoned() {
        let metrics = CommandMetrics::default();
        drop(metrics.received(CommandKind::Move));
        assert_eq!(completed(&metrics, "abandoned"), Some(1.0));
        assert_eq!(timed(&metrics), Some(0.0));
    }

    #[test]
    fn protocol_names_become_short_labels() {
        for (name, label) in [
            (crate::proto::Side::Blufor.as_str_name(), "blufor"),
            (
                crate::proto::UnitCategory::Helicopter.as_str_name(),
                "helicopter",
            ),
        ] {
            let series = format!("a{{b=\"{label}\"}}");
            let value = value_of(&series, |registry| {
                registry.register_collector(Box::new(OneName(name)));
            });
            assert_eq!(value, Some(1.0), "{name}");
        }
    }

    #[derive(Debug)]
    struct OneName(&'static str);

    impl Collector for OneName {
        fn encode(&self, mut encoder: DescriptorEncoder) -> fmt::Result {
            let mut metric = encoder.encode_descriptor("a", "a", None, MetricType::Gauge)?;
            let labels = [("b", ProtoName(self.0))];
            ConstGauge::new(1i64).encode(metric.encode_family(&labels)?)
        }
    }
}
