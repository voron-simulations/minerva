//! Minerva gRPC server: a state cache fed by a simulation engine, and
//! command dispatch back to it. See [`StateCache`], [`Dispatcher`] and
//! [`ServerHandle`]. What it records about itself is in [`metrics`].

pub mod proto {
    #![allow(clippy::all)]
    // minerva.v1.rs itself does `include!("minerva.v1.tonic.rs")` at its tail
    // (the neoeinstein-prost/tonic plugin pair links them that way), so
    // including it here pulls in both generated files.
    include!("gen/minerva/v1/minerva.v1.rs");
}

mod commands;
pub mod geo;
mod ids;
pub mod metrics;
mod server;
mod services;
mod state;
mod world;

pub use commands::{Command, CommandKind, CommandOutcome, CommandSink, Dispatcher, Target};
pub use ids::{CommandId, GroupId, UnitId};
pub use metrics::{AdapterMetrics, DEFAULT_METRICS_ADDR, MetricsEndpoint};
pub use server::{ServerConfig, ServerHandle, serve};
pub use state::StateCache;
pub use world::{InvalidWorld, SimulationInfo, WorldBounds};
