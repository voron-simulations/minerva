//! Arma 3 plugin wrapper around `minerva-server`: pushes Arma state into the
//! server's [`minerva_server::StateCache`] and executes commands dispatched
//! back to it. See `AGENTS.md` for the SQF side.

use std::env::VarError;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use arma_rs::{Context, ContextState, Extension, Group, arma};
use minerva_server::{
    CommandId, CommandOutcome, CommandSink, GroupId, ServerConfig, ServerHandle, UnitId, proto,
};

mod convert;
mod sink;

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

/// Cloning just clones the inner `Arc`s, so a clone obtained from a
/// `Context` borrow can outlive that borrow (needed in [`cmd_start`], which
/// must move its `Context` into the [`ArmaCommandSink`] it stores).
#[derive(Default, Clone)]
struct AppState {
    server: Arc<Mutex<Option<ServerHandle>>>,
}

fn lock(mutex: &Mutex<Option<ServerHandle>>) -> MutexGuard<'_, Option<ServerHandle>> {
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
        Some(handle) => f(handle),
        None => Err("minerva: not started".to_string()),
    }
}

#[arma]
pub fn init() -> Extension {
    Extension::build()
        .version(env!("CARGO_PKG_VERSION").to_string())
        .state(AppState::default())
        .command("start", cmd_start)
        .command("stop", cmd_stop)
        .command("reset", cmd_reset)
        .group(
            "sim",
            Group::new()
                .command("info", cmd_sim_info)
                .command("state", cmd_sim_state)
                .command("locations", cmd_sim_locations),
        )
        .group(
            "group",
            Group::new()
                .command("upsert", cmd_group_upsert)
                .command("remove", cmd_group_remove),
        )
        .group("unit", Group::new().command("remove", cmd_unit_remove))
        .group("command", Group::new().command("ack", cmd_command_ack))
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
    if let Some(handle) = guard.as_ref() {
        return Ok(handle.local_addr().to_string());
    }

    // `var` (not `var_os`) so a set-but-non-UTF-8 value fails loudly rather
    // than being silently ignored in favor of the SQF address.
    let env_override = match std::env::var(LISTEN_ADDR_ENV) {
        Ok(value) => Some(value),
        Err(VarError::NotPresent) => None,
        Err(VarError::NotUnicode(_)) => {
            return Err(format!("{LISTEN_ADDR_ENV} is not valid UTF-8"));
        }
    };
    let addr = resolve_listen_addr(&sqf_addr, env_override.as_deref());
    let socket_addr: SocketAddr = addr
        .parse()
        .map_err(|err| format!("invalid address {addr:?}: {err}"))?;
    let sink: Arc<dyn CommandSink> = Arc::new(ArmaCommandSink::new(ctx));
    let config = ServerConfig {
        addr: socket_addr,
        ..ServerConfig::default()
    };
    let handle = ServerHandle::spawn(config, sink).map_err(|err| err.to_string())?;
    let bound = handle.local_addr().to_string();
    *guard = Some(handle);
    Ok(bound)
}

fn cmd_stop(ctx: Context) -> Result<bool, String> {
    let app = app_state(&ctx)?;
    Ok(lock(&app.server).take().is_some())
}

fn cmd_reset(ctx: Context) -> Result<bool, String> {
    let app = app_state(&ctx)?;
    let guard = lock(&app.server);
    match guard.as_ref() {
        Some(handle) => {
            handle.state().clear();
            handle.dispatcher().cancel_all();
            Ok(true)
        }
        None => Ok(false),
    }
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
    with_server(&ctx, |handle| {
        handle.state().set_simulation_info(proto::SimulationInfo {
            world_name,
            // Set here rather than passed from SQF: this crate is the Arma 3
            // adapter, so it is the authority on which engine it is.
            engine: "arma3".to_string(),
            world_size: Some(proto::WorldSize {
                x_meters: world_size[0],
                y_meters: world_size[1],
            }),
            factions,
            // Left empty on purpose: the server reports the command sink's
            // own list from `GetSimulationInfo`, whatever is cached here.
            supported_commands: Vec::new(),
            simulation_start_sim_time: convert::unix_time_from_arma_date(start_date),
            simulation_start_real_time: std::time::SystemTime::now()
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
    has_task: bool,
    waypoints: Vec<(String, [f64; 3])>,
    units: Vec<GroupUpsertUnit>,
) -> Result<(), String> {
    let id = validate_id("group", id)?;
    let side = convert::side_from_str(&side)?;
    let waypoints = waypoints
        .into_iter()
        .filter_map(|(waypoint_type, position)| {
            convert::waypoint_from_parts(&waypoint_type, position)
        })
        .collect();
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
                has_task,
                waypoints,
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
    use super::{resolve_listen_addr, validate_id};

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
