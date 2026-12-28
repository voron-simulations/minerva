//! DCS World adapter for `minerva-server`. DCS state is only reachable from Lua,
//! so two scripts (`dcs/lua/`) read the engine into flat tables and apply
//! ready-made task tables; every decision is taken here. See `dcs/AGENTS.md`.
//!
//! [`bridge`] is the only module that knows about Lua, and [`mission`] the only
//! one that keeps state between ticks. The rest are plain functions of their
//! arguments.

pub mod bridge;
pub mod budget;
pub mod geo;
pub mod mission;
pub mod model;
pub mod queue;
pub mod route;
pub mod tasks;
