//! Arma 3 plugin wrapper around `minerva-server`: pushes Arma state into the
//! server's [`minerva_server::StateCache`] and executes commands dispatched
//! back to it. See `AGENTS.md` for the SQF side.

use std::env::VarError;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use arma_rs::{Context, ContextState, DirectReturn, Extension, Group, Value, arma};
use minerva_server::metrics::resolve_metrics_addr;
use minerva_server::{
    AdapterMetrics, CommandId, CommandOutcome, CommandSink, DEFAULT_METRICS_ADDR, GroupId,
    MetricsEndpoint, ServerConfig, ServerHandle, SimulationInfo, UnitId, WorldBounds, proto,
};

mod convert;
mod followers;
mod metrics;
mod sink;

use metrics::{ArmaMetrics, Call, Health, PushTurns};
use sink::ArmaCommandSink;

/// A dedicated server has no mission hook to set `GVAR(listenAddress)` before
/// `postInit` runs, so the operator (e.g. a systemd unit) overrides the
/// address from the environment instead.
const LISTEN_ADDR_ENV: &str = "MINERVA_LISTEN_ADDR";

/// Picks the address `start` binds. An empty override counts as unset so that
/// `Environment=MINERVA_LISTEN_ADDR=` in a unit file doesn't turn into a
/// confusing "invalid address \"\"" failure.
fn resolve_listen_addr(sqf_arg: &str, env_override: Option<&str>) -> String {
    match env_override {
        Some(addr) if !addr.is_empty() => addr.to_string(),
        _ => sqf_arg.to_string(),
    }
}

/// Overrides [`DEFAULT_METRICS_ADDR`]. From the environment for the same reason.
const METRICS_ADDR_ENV: &str = "MINERVA_METRICS_ADDR";

/// `SimulationInfo.engine`, and the adapter's name in metrics. Set here rather than
/// passed from SQF: this crate is the Arma 3 adapter, so it is the authority on
/// which engine it is.
const ENGINE: &str = "arma3";

/// Turns on the addon's AI diagnostics log. From the environment for the same
/// reason as [`LISTEN_ADDR_ENV`].
const DIAGNOSTICS_ENV: &str = "MINERVA_DIAGNOSTICS";

/// `var` (not `var_os`) so a set-but-non-UTF-8 value fails loudly rather than
/// being taken for an unset one.
fn env_value(name: &str) -> Result<Option<String>, String> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(VarError::NotPresent) => Ok(None),
        Err(VarError::NotUnicode(_)) => Err(format!("{name} is not valid UTF-8")),
    }
}

/// Whether diagnostics are on. Empty counts as unset, as for the listen
/// address. Anything but `0` or `1` is an error: an operator who wrote `true`
/// would otherwise wait for a log that never comes.
fn parse_diagnostics(value: Option<&str>) -> Result<bool, String> {
    match value {
        None | Some("" | "0") => Ok(false),
        Some("1") => Ok(true),
        Some(other) => Err(format!("{DIAGNOSTICS_ENV} must be 0 or 1, not {other:?}")),
    }
}

/// Cloning just clones the inner `Arc`s, so a clone obtained from a
/// `Context` borrow can outlive that borrow (needed in [`cmd_start`], which
/// must move its `Context` into the [`ArmaCommandSink`] it stores).
#[derive(Clone)]
struct AppState {
    server: Arc<Mutex<Option<Running>>>,
    metrics: ArmaMetrics,
    default_metrics_addr: SocketAddr,
}

struct Running {
    handle: ServerHandle,
    /// What was wrong with [`METRICS_ADDR_ENV`], if anything.
    metrics_problem: Option<String>,
}

fn lock(mutex: &Mutex<Option<Running>>) -> MutexGuard<'_, Option<Running>> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn app_state(ctx: &Context) -> Result<AppState, String> {
    ctx.global()
        .get::<AppState>()
        .cloned()
        .ok_or_else(|| "minerva: extension state not initialized".to_string())
}

/// Runs `f` with the running server's handle, or fails if `start` hasn't
/// been called (or `stop` has).
fn with_server<T>(
    ctx: &Context,
    f: impl FnOnce(&ServerHandle) -> Result<T, String>,
) -> Result<T, String> {
    let app = app_state(ctx)?;
    let guard = lock(&app.server);
    match guard.as_ref() {
        Some(running) => f(&running.handle),
        None => Err("minerva: not started".to_string()),
    }
}

#[arma]
pub fn init() -> Extension {
    extension(DEFAULT_METRICS_ADDR)
}

/// The extension, serving metrics on `default_metrics_addr` unless the environment
/// says otherwise. Apart from [`init`] for the tests, which run side by side and
/// cannot share one port.
pub fn extension(default_metrics_addr: SocketAddr) -> Extension {
    let metrics = ArmaMetrics::default();

    // Wraps a handler so that its calls are recorded. A macro because it has to
    // hand `arma-rs` a closure with the very arguments the handler takes.
    macro_rules! observed {
        ($call:ident, $handler:ident($($arg:ident),*)) => {{
            let metrics = metrics.clone();
            move |$($arg),*| metrics.observe(Call::$call, || $handler($($arg),*))
        }};
    }

    Extension::build()
        .version(env!("CARGO_PKG_VERSION").to_string())
        .state(AppState {
            server: Arc::default(),
            metrics: metrics.clone(),
            default_metrics_addr,
        })
        .command("start", observed!(Start, cmd_start(ctx, sqf_addr)))
        .command("stop", observed!(Stop, cmd_stop(ctx)))
        .command("reset", observed!(Reset, cmd_reset(ctx)))
        .command("diagnostics", observed!(Diagnostics, cmd_diagnostics()))
        .command("metrics", observed!(Metrics, cmd_metrics(ctx)))
        .group(
            "sim",
            Group::new()
                .command(
                    "info",
                    observed!(
                        SimInfo,
                        cmd_sim_info(ctx, world_name, world_size, factions, start_date)
                    ),
                )
                .command(
                    "state",
                    observed!(
                        SimState,
                        cmd_sim_state(ctx, date, time_acceleration, overcast, wind)
                    ),
                )
                .command(
                    "locations",
                    observed!(SimLocations, cmd_sim_locations(ctx, locations)),
                )
                .command(
                    "health",
                    observed!(
                        SimHealth,
                        cmd_sim_health(ctx, fps, mission_seconds, counts, turns)
                    ),
                ),
        )
        .group(
            "followers",
            Group::new().command(
                "step",
                observed!(
                    FollowersStep,
                    cmd_followers_step(ctx, elapsed, is_route_done, leader, followers)
                ),
            ),
        )
        .group(
            "group",
            Group::new()
                .command(
                    "upsert",
                    observed!(
                        GroupUpsert,
                        cmd_group_upsert(
                            ctx,
                            id,
                            side,
                            name,
                            player_controlled,
                            readiness,
                            is_supporting,
                            current_waypoint,
                            waypoints,
                            units
                        )
                    ),
                )
                .command("remove", observed!(GroupRemove, cmd_group_remove(ctx, id))),
        )
        .group(
            "unit",
            Group::new().command("remove", observed!(UnitRemove, cmd_unit_remove(ctx, id))),
        )
        .group(
            "command",
            Group::new().command(
                "ack",
                observed!(CommandAck, cmd_command_ack(ctx, command_id, ok, reason)),
            ),
        )
        .finish()
}

/// Idempotent: if already started, returns the existing bound address without
/// touching `sqf_addr` or the environment. Otherwise binds `sqf_addr`, unless
/// [`LISTEN_ADDR_ENV`] overrides it, and returns the address actually bound.
fn cmd_start(ctx: Context, sqf_addr: String) -> Result<String, String> {
    // Owned (Arc-backed) clone so it outlives the `&ctx` borrow it came
    // from — `ctx` itself is moved into the sink below. `guard` then
    // borrows from this owned `app`, not from `ctx`, so it can stay held
    // across that move: the whole idempotency-check + spawn + store stays
    // one critical section, so two racing `start` calls can't both spawn a
    // server.
    let app = app_state(&ctx)?;
    let mut guard = lock(&app.server);
    if let Some(running) = guard.as_ref() {
        return Ok(running.handle.local_addr().to_string());
    }

    let env_override = env_value(LISTEN_ADDR_ENV)?;
    let addr = resolve_listen_addr(&sqf_addr, env_override.as_deref());
    let socket_addr: SocketAddr = addr
        .parse()
        .map_err(|err| format!("invalid address {addr:?}: {err}"))?;
    let (metrics_addr, metrics_problem) = match env_value(METRICS_ADDR_ENV) {
        Ok(value) => resolve_metrics_addr(value.as_deref(), app.default_metrics_addr),
        Err(problem) => {
            let default = app.default_metrics_addr;
            (default, Some(format!("{problem}, using {default} instead")))
        }
    };
    let mut adapter = AdapterMetrics::new(ENGINE, env!("CARGO_PKG_VERSION"));
    app.metrics.register(&mut adapter.registry);
    let sink: Arc<dyn CommandSink> = Arc::new(ArmaCommandSink::new(ctx));
    let config = ServerConfig {
        addr: socket_addr,
        metrics_addr,
        ..ServerConfig::default()
    };
    let handle = ServerHandle::spawn(config, sink, adapter).map_err(|err| err.to_string())?;
    let bound = handle.local_addr().to_string();
    *guard = Some(Running {
        handle,
        metrics_problem,
    });
    Ok(bound)
}

fn cmd_stop(ctx: Context) -> Result<bool, String> {
    let app = app_state(&ctx)?;
    app.metrics.forget_health();
    Ok(lock(&app.server).take().is_some())
}

fn cmd_reset(ctx: Context) -> Result<bool, String> {
    let app = app_state(&ctx)?;
    app.metrics.forget_health();
    let guard = lock(&app.server);
    match guard.as_ref() {
        Some(Running { handle, .. }) => {
            handle.state().clear();
            handle.dispatcher().cancel_all();
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Asked by the addon once at init; SQF cannot read the environment itself.
fn cmd_diagnostics() -> Result<bool, String> {
    parse_diagnostics(env_value(DIAGNOSTICS_ENV)?.as_deref())
}

/// Asked by the addon after `start`, because the extension has no log of its own:
/// the address metrics are served on, or an error if they are not or if that is
/// not the address that was configured. Not part of `start`'s result, since none
/// of this keeps the server from running.
fn cmd_metrics(ctx: Context) -> Result<String, String> {
    let app = app_state(&ctx)?;
    let guard = lock(&app.server);
    let running = guard.as_ref().ok_or("minerva: not started")?;
    match (running.handle.metrics(), &running.metrics_problem) {
        (MetricsEndpoint::Listening(addr), None) => Ok(addr.to_string()),
        (MetricsEndpoint::Listening(_), Some(problem)) => Err(problem.clone()),
        (MetricsEndpoint::Failed(reason), None) => Err(reason.clone()),
        (MetricsEndpoint::Failed(reason), Some(problem)) => Err(format!("{problem}; {reason}")),
    }
}

/// Sent by `fnc_reportHealth.sqf` every few seconds: `[diag_fps, diag_fpsMin]`,
/// mission time, `[players, AI units, watched groups]`, and the turns since the
/// last call as `[pushed, skipped]`.
fn cmd_sim_health(
    ctx: Context,
    fps: [f64; 2],
    mission_seconds: f64,
    counts: [u32; 3],
    turns: [u32; 2],
) -> Result<(), String> {
    let [fps, fps_min] = fps;
    let [players, ai_units, watched_groups] = counts;
    let [pushed, skipped] = turns;
    let health = Health {
        fps,
        fps_min,
        mission_seconds,
        players,
        ai_units,
        watched_groups,
    };
    let turns = PushTurns { pushed, skipped };
    app_state(&ctx)?.metrics.report(health, turns);
    Ok(())
}

/// Asked by `fnc_updateRouteWatches.sqf` for each group on a route; see
/// [`followers::step_group`].
fn cmd_followers_step(
    ctx: Context,
    elapsed: f64,
    is_route_done: bool,
    leader: followers::Point,
    followers: Vec<(followers::Point, Value)>,
) -> Result<DirectReturn, String> {
    let metrics = app_state(&ctx)?.metrics;
    let (is_over, answers) =
        followers::step_group(elapsed, is_route_done, leader, followers, |action| {
            metrics.follower(action);
        })?;
    Ok(Value::direct(Value::Array(vec![
        Value::Boolean(is_over),
        answers,
    ])))
}

fn cmd_sim_info(
    ctx: Context,
    world_name: String,
    world_size: [f64; 2],
    factions: Vec<(String, String)>,
    start_date: [i64; 5],
) -> Result<(), String> {
    let factions = factions
        .into_iter()
        .map(|(name, side)| {
            Ok(proto::Faction {
                name,
                side: convert::side_from_str(&side)? as i32,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let world_bounds = WorldBounds::from_size(world_size).map_err(|err| err.to_string())?;
    with_server(&ctx, |handle| {
        handle.state().set_simulation_info(SimulationInfo {
            world_name,
            engine: ENGINE.to_string(),
            world_bounds,
            // Arma's config has a rough latitude and longitude for a map, but
            // no projection that its grid follows.
            geo_reference: None,
            factions,
            start_sim_time: convert::unix_time_from_arma_date(start_date),
            start_real_time: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or_default(),
        });
        Ok(())
    })
}

fn cmd_sim_state(
    ctx: Context,
    date: [i64; 5],
    time_acceleration: f32,
    overcast: f32,
    wind: [f32; 3],
) -> Result<(), String> {
    let (wind_speed, wind_direction) = convert::wind_speed_direction(wind);
    with_server(&ctx, |handle| {
        handle
            .state()
            .set_simulation_state(proto::SimulationStateUpdate {
                simulation_time: convert::unix_time_from_arma_date(date),
                time_acceleration,
                weather: Some(proto::Weather {
                    overcast,
                    wind_speed,
                    wind_direction,
                }),
            });
        Ok(())
    })
}

/// `(id, type, name, posASL)`, see [`convert::location_from_parts`].
type MapLocation = (String, String, String, [f64; 3]);

/// Replaces the whole location list.
fn cmd_sim_locations(ctx: Context, locations: Vec<MapLocation>) -> Result<(), String> {
    let locations = locations
        .into_iter()
        .map(|(id, location_type, name, pos_asl)| {
            let id = validate_id("location", id)?;
            Ok(convert::location_from_parts(
                id,
                &location_type,
                name,
                pos_asl,
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    with_server(&ctx, |handle| {
        handle.state().set_locations(locations);
        Ok(())
    })
}

/// Rejects the ids a nil or null source produces. SQF stringifies nil as
/// `any` and a null object's `netId` is empty, and neither is a real id.
/// Release builds of `arma-rs` already refuse an unquoted `any` while parsing
/// a `String`, but debug builds accept it (and either build accepts a quoted
/// one), so without this check a SQF bug that leaves an id nil is only
/// caught in release builds, with an opaque return code instead of a message.
fn validate_id(kind: &str, id: String) -> Result<String, String> {
    if id.is_empty() || id == "any" {
        return Err(format!(
            "invalid {kind} id {id:?}: nil or empty, check how SQF obtained it (BIS_fnc_netId)"
        ));
    }
    Ok(id)
}

/// A `group:upsert` unit arg: `(id, kind, type, posASL, dir, velocity,
/// damage)`. No `group_id` -- the server fills that in from the containing
/// group's own id.
type GroupUpsertUnit = (String, String, String, [f64; 3], f32, [f32; 3], f32);

#[allow(clippy::too_many_arguments)]
fn cmd_group_upsert(
    ctx: Context,
    id: String,
    side: String,
    name: String,
    player_controlled: bool,
    readiness: [f32; 3],
    is_supporting: bool,
    current_waypoint: i64,
    waypoints: Vec<(String, [f64; 3])>,
    units: Vec<GroupUpsertUnit>,
) -> Result<(), String> {
    let id = validate_id("group", id)?;
    let side = convert::side_from_str(&side)?;
    let orders = convert::orders_from_route(is_supporting, current_waypoint, waypoints);
    let units = units
        .into_iter()
        .map(
            |(unit_id, kind, unit_type, pos_asl, dir, velocity, damage)| {
                let unit_id = validate_id("unit", unit_id)?;
                Ok(convert::unit_from_parts(
                    unit_id, &kind, unit_type, pos_asl, dir, velocity, damage,
                ))
            },
        )
        .collect::<Result<Vec<_>, String>>()?;
    with_server(&ctx, |handle| {
        handle.state().upsert_group_with_units(
            proto::Group {
                id,
                side: side as i32,
                readiness: Some(proto::GroupReadiness {
                    fuel_state: readiness[0],
                    ammo_state: readiness[1],
                    health_state: readiness[2],
                }),
                has_task: orders.has_task,
                waypoints: orders.waypoints,
                units: Vec::new(),
                name,
                player_controlled,
            },
            units,
        );
        Ok(())
    })
}

fn cmd_group_remove(ctx: Context, id: String) -> Result<bool, String> {
    let id = validate_id("group", id)?;
    with_server(&ctx, |handle| {
        Ok(handle.state().remove_group(&GroupId::from(id)).is_some())
    })
}

fn cmd_unit_remove(ctx: Context, id: String) -> Result<bool, String> {
    let id = validate_id("unit", id)?;
    with_server(&ctx, |handle| {
        Ok(handle.state().remove_unit(&UnitId::from(id)).is_some())
    })
}

fn cmd_command_ack(
    ctx: Context,
    command_id: u64,
    ok: bool,
    reason: String,
) -> Result<bool, String> {
    with_server(&ctx, |handle| {
        let outcome = if ok {
            CommandOutcome::Success
        } else {
            CommandOutcome::Failure(reason)
        };
        Ok(handle
            .dispatcher()
            .complete(CommandId::from(command_id), outcome))
    })
}

#[cfg(test)]
mod tests {
    use super::{parse_diagnostics, resolve_listen_addr, validate_id};

    #[test]
    fn diagnostics_are_off_unless_set_to_1() {
        for off in [None, Some(""), Some("0")] {
            assert_eq!(parse_diagnostics(off), Ok(false), "{off:?}");
        }
        assert_eq!(parse_diagnostics(Some("1")), Ok(true));
    }

    #[test]
    fn unknown_diagnostics_values_are_refused() {
        for bad in ["true", "on", " 1", "2"] {
            assert!(parse_diagnostics(Some(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn validate_id_accepts_a_netid() {
        assert_eq!(
            validate_id("group", "2:5".to_string()),
            Ok("2:5".to_string())
        );
    }

    #[test]
    fn validate_id_rejects_empty_and_nil() {
        for bad in ["", "any"] {
            match validate_id("unit", bad.to_string()) {
                Err(err) => assert!(err.contains("invalid unit id"), "{err}"),
                Ok(id) => panic!("{id:?} must be rejected"),
            }
        }
    }

    #[test]
    fn sqf_address_is_used_without_override() {
        assert_eq!(
            resolve_listen_addr("127.0.0.1:50051", None),
            "127.0.0.1:50051"
        );
    }

    #[test]
    fn env_override_wins_over_sqf_address() {
        assert_eq!(
            resolve_listen_addr("127.0.0.1:50051", Some("0.0.0.0:6000")),
            "0.0.0.0:6000"
        );
    }

    #[test]
    fn empty_env_override_counts_as_unset() {
        assert_eq!(
            resolve_listen_addr("127.0.0.1:50051", Some("")),
            "127.0.0.1:50051"
        );
    }
}
