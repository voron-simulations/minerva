//! What this adapter counts besides what the server does: calls from the addon,
//! what became of stalled followers, and how the game itself is doing.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use minerva_server::metrics::with_series;
use minerva_server::{label_enum, label_value};
use prometheus_client::collector::Collector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::MetricType;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::ConstGauge;
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::Registry;

use crate::followers::{Action, Direction};

label_enum! {
    /// A function the addon calls, by the name it has there and in the log.
    pub enum Call {
        Start => "start",
        Stop => "stop",
        Reset => "reset",
        Diagnostics => "diagnostics",
        Metrics => "metrics",
        SimInfo => "sim:info",
        SimState => "sim:state",
        SimLocations => "sim:locations",
        SimHealth => "sim:health",
        FollowersStep => "followers:step",
        GroupUpsert => "group:upsert",
        GroupRemove => "group:remove",
        UnitRemove => "unit:remove",
        CommandAck => "command:ack",
    }
}

label_enum! {
    enum CallResult {
        Ok => "ok",
        Error => "error",
    }
}

label_enum! {
    enum Turn {
        Pushed => "pushed",
        Skipped => "skipped",
    }
}

label_value!(Direction);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EncodeLabelSet)]
struct CallLabels {
    command: Call,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EncodeLabelSet)]
struct CallResultLabels {
    command: Call,
    result: CallResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EncodeLabelSet)]
struct KickLabels {
    direction: Direction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EncodeLabelSet)]
struct TurnLabels {
    result: Turn,
}

/// From a call that only takes a lock to a stall of several frames.
const CALL_SECONDS: [f64; 8] = [
    0.000_01, 0.000_025, 0.000_05, 0.000_1, 0.000_25, 0.001, 0.01, 0.1,
];

fn call_histogram() -> Histogram {
    Histogram::new(CALL_SECONDS)
}

/// What `fnc_reportHealth.sqf` reads from the game every few seconds.
#[derive(Debug, Clone, Copy)]
pub struct Health {
    pub fps: f64,
    pub fps_min: f64,
    pub mission_seconds: f64,
    pub players: u32,
    pub ai_units: u32,
    pub watched_groups: u32,
}

/// Group pushes since the previous report.
#[derive(Debug, Clone, Copy)]
pub struct PushTurns {
    pub pushed: u32,
    pub skipped: u32,
}

/// Cloning it clones handles to the same metrics. They belong to the extension,
/// not to a server, so that they go on across a `stop` and `start`.
#[derive(Clone)]
pub struct ArmaMetrics {
    calls: Family<CallResultLabels, Counter>,
    call_duration: Family<CallLabels, Histogram, fn() -> Histogram>,
    kicks: Family<KickLabels, Counter>,
    hand_backs: Counter,
    give_ups: Counter,
    push_turns: Family<TurnLabels, Counter>,
    health: LatestHealth,
}

impl Default for ArmaMetrics {
    fn default() -> Self {
        let calls = || Call::ALL.iter().map(|&command| CallLabels { command });
        let results = calls().flat_map(|CallLabels { command }| {
            CallResult::ALL
                .iter()
                .map(move |&result| CallResultLabels { command, result })
        });
        let directions = Direction::SEQUENCE.iter();
        let turns = Turn::ALL.iter();
        Self {
            calls: with_series(Family::default(), results),
            call_duration: with_series(
                Family::new_with_constructor(call_histogram as fn() -> Histogram),
                calls(),
            ),
            kicks: with_series(
                Family::default(),
                directions.map(|&direction| KickLabels { direction }),
            ),
            hand_backs: Counter::default(),
            give_ups: Counter::default(),
            push_turns: with_series(
                Family::default(),
                turns.map(|&result| TurnLabels { result }),
            ),
            health: LatestHealth::default(),
        }
    }
}

impl ArmaMetrics {
    /// Runs the handler of `command` and records how long it took and whether it
    /// failed.
    pub fn observe<T>(
        &self,
        command: Call,
        handler: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let started = Instant::now();
        let answer = handler();
        self.call_duration
            .get_or_create(&CallLabels { command })
            .observe(started.elapsed().as_secs_f64());
        let result = match answer {
            Ok(_) => CallResult::Ok,
            Err(_) => CallResult::Error,
        };
        self.calls
            .get_or_create(&CallResultLabels { command, result })
            .inc();
        answer
    }

    pub fn follower(&self, action: Action) {
        match action {
            Action::None => {}
            Action::Kick { direction } => {
                self.kicks.get_or_create(&KickLabels { direction }).inc();
            }
            Action::HandBack { .. } => {
                self.hand_backs.inc();
            }
            Action::GiveUp { .. } => {
                self.give_ups.inc();
            }
        }
    }

    pub fn report(&self, health: Health, turns: PushTurns) {
        self.health.set(Some(health));
        for (result, count) in [(Turn::Pushed, turns.pushed), (Turn::Skipped, turns.skipped)] {
            let labels = TurnLabels { result };
            self.push_turns
                .get_or_create(&labels)
                .inc_by(u64::from(count));
        }
    }

    /// For when the mission is over: without it, the last frame rate would be
    /// reported for as long as the process lives.
    pub fn forget_health(&self) {
        self.health.set(None);
    }

    pub fn register(&self, registry: &mut Registry) {
        registry.register(
            "minerva_arma_extension_calls",
            "Calls from the addon, by function and result. One whose arguments cannot be parsed fails before it is counted",
            self.calls.clone(),
        );
        registry.register(
            "minerva_arma_extension_call_duration_seconds",
            "Time the game waited for a call from the addon, without converting the arguments and the result",
            self.call_duration.clone(),
        );
        registry.register(
            "minerva_arma_follower_kicks",
            "Kicks of stalled followers, by the direction decided on. The addon goes another way if the terrain demands it, and an order it cannot give at all is decided on, and counted, again",
            self.kicks.clone(),
        );
        registry.register(
            "minerva_arma_follower_hand_backs",
            "Kicked followers told to follow their leader again",
            self.hand_backs.clone(),
        );
        registry.register(
            "minerva_arma_follower_give_ups",
            "Followers left alone after every kick was in vain",
            self.give_ups.clone(),
        );
        registry.register(
            "minerva_arma_push_turns",
            "Turns of groups to be pushed, by whether there was a call to make (failed ones included) or nothing had changed",
            self.push_turns.clone(),
        );
        registry.register_collector(Box::new(self.health.clone()));
    }
}

/// `None` while no mission has reported, in which case there are no series either.
#[derive(Debug, Clone, Default)]
struct LatestHealth(Arc<Mutex<Option<Health>>>);

impl LatestHealth {
    fn get(&self) -> Option<Health> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, health: Option<Health>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = health;
    }
}

impl Collector for LatestHealth {
    fn encode(&self, mut encoder: DescriptorEncoder) -> fmt::Result {
        let Some(health) = self.get() else {
            return Ok(());
        };
        for (name, help, value) in [
            (
                "minerva_arma_fps",
                "Frames per second of the game, averaged over 16 frames (diag_fps)",
                health.fps,
            ),
            (
                "minerva_arma_fps_min",
                "Frames per second by the slowest of 16 frames (diag_fpsMin)",
                health.fps_min,
            ),
            (
                "minerva_arma_mission_time_seconds",
                "Time since the mission started",
                health.mission_seconds,
            ),
            (
                "minerva_arma_players",
                "Players connected, without headless clients",
                f64::from(health.players),
            ),
            (
                "minerva_arma_ai_units",
                "Living soldiers and crew members that no player controls",
                f64::from(health.ai_units),
            ),
            (
                "minerva_arma_watched_groups",
                "Groups on a route whose followers are watched for stalling",
                f64::from(health.watched_groups),
            ),
        ] {
            let metric = encoder.encode_descriptor(name, help, None, MetricType::Gauge)?;
            ConstGauge::new(value).encode(metric)?;
        }
        Ok(())
    }
}
