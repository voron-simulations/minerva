//! The functions Lua calls. Decodes their arguments, forwards to [`Mission`] and
//! encodes the result; anything wrong becomes a Lua error, which the scripts
//! catch and log.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use minerva_server::metrics::resolve_metrics_addr;
use minerva_server::{
    AdapterMetrics, GroupId, MetricsEndpoint, ServerConfig, ServerHandle, SimulationInfo, proto,
};
use mlua::{FromLua, IntoLua, Lua, LuaString, Table, Value};
use parking_lot::Mutex;

use crate::geo;
use crate::mission::{Assignment, Mission, Reading};
use crate::model::{self, Airbase, Category, GroupSnapshot, Planar, UnitSnapshot, Vec3};
use crate::queue::OrderQueue;
use crate::tasks::{Node, Step};

/// Overrides the address in the configuration file, as for the Arma 3 adapter.
const LISTEN_ADDR_ENV: &str = "MINERVA_LISTEN_ADDR";

const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:50051";

/// The same for the address metrics are served on.
const METRICS_ADDR_ENV: &str = "MINERVA_METRICS_ADDR";

/// `SimulationInfo.engine`, and the adapter's name in metrics.
const ENGINE: &str = "dcs";

/// The server and the running mission. DCS gives every mission a Lua state of its
/// own while the server should outlive them, so this belongs to the process.
pub struct Adapter {
    command_timeout: Duration,
    default_metrics_addr: SocketAddr,
    /// Separate from `running`: the gRPC threads fill it while they hold the
    /// dispatcher's lock, which the simulation thread takes while it holds
    /// `running`.
    queue: Arc<OrderQueue>,
    running: Mutex<Option<Running>>,
    /// Whether the mission script was loaded since the last mission ended. Not part
    /// of `running`: a script whose mission cannot start has been loaded all the same.
    script_loaded: AtomicBool,
}

/// What Lua needs to know about a mission that has started.
struct Started {
    address: SocketAddr,
    /// Where to sample the wind.
    wind_point: Planar,
    /// What was left out because it made no sense.
    problems: Vec<String>,
}

struct Running {
    server: ServerHandle,
    /// `None` between missions.
    mission: Option<Mission>,
}

/// The adapter all Lua states of this process share.
pub fn global() -> Arc<Adapter> {
    static ADAPTER: OnceLock<Arc<Adapter>> = OnceLock::new();
    ADAPTER
        .get_or_init(|| {
            let defaults = ServerConfig::default();
            Arc::new(Adapter::new(
                defaults.command_timeout,
                defaults.metrics_addr,
            ))
        })
        .clone()
}

impl Adapter {
    /// Metrics are served on `default_metrics_addr` unless something else is
    /// configured.
    pub fn new(command_timeout: Duration, default_metrics_addr: SocketAddr) -> Self {
        Self {
            command_timeout,
            default_metrics_addr,
            queue: Arc::new(OrderQueue::new(command_timeout)),
            running: Mutex::new(None),
            script_loaded: AtomicBool::new(false),
        }
    }

    fn with_mission<T>(
        &self,
        f: impl FnOnce(&ServerHandle, &mut Mission) -> mlua::Result<T>,
    ) -> mlua::Result<T> {
        match self.running.lock().as_mut() {
            Some(Running {
                server,
                mission: Some(mission),
            }) => f(server, mission),
            _ => Err(mlua::Error::runtime("minerva: no mission is running")),
        }
    }

    /// Starts the server unless an earlier mission did, and replaces whatever that
    /// mission left behind. Returns the address the server listens on.
    fn mission_start(&self, info: MissionInfo) -> Result<Started, String> {
        let midnight = model::midnight(info.year, info.month, info.day)?;
        let airbases = info.airbases.iter().map(|airbase| airbase.position);
        let points: Vec<_> = airbases
            .chain(info.units)
            .filter(|position| position.is_finite())
            .map(Vec3::planar)
            .collect();
        let world_bounds = geo::world_bounds(points.iter().map(|at| [at.east, at.north]))?;
        // There are no bounds without a point.
        let wind_point = *points.first().ok_or("nothing on the map")?;
        let mission = Mission::new(midnight);
        let mut problems = info.problems;

        let mut guard = self.running.lock();
        let running = match guard.take() {
            Some(running) => guard.insert(running),
            None => {
                let (server, problem) =
                    self.spawn_server(info.listen_address, info.metrics_address)?;
                problems.extend(problem);
                guard.insert(Running {
                    server,
                    mission: None,
                })
            }
        };
        self.reset(running);
        let state = running.server.state();
        state.set_locations(info.airbases.iter().filter_map(model::location).collect());
        state.set_simulation_info(SimulationInfo {
            engine: ENGINE.to_string(),
            world_name: info.theatre,
            world_bounds,
            geo_reference: None,
            factions: Vec::new(),
            start_sim_time: mission.unix_time(info.abs_time),
            start_real_time: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_secs() as i64)
                .unwrap_or_default(),
        });
        running.mission = Some(mission);
        Ok(Started {
            address: running.server.local_addr(),
            wind_point,
            problems,
        })
    }

    /// Also returns what is wrong with the metrics endpoint, if anything.
    fn spawn_server(
        &self,
        listen_configured: Option<String>,
        metrics_configured: Option<String>,
    ) -> Result<(ServerHandle, Option<String>), String> {
        let from_env = env_value(LISTEN_ADDR_ENV);
        let address = configured(listen_configured.as_deref(), from_env.as_deref())
            .unwrap_or(DEFAULT_LISTEN_ADDR);
        let from_env = env_value(METRICS_ADDR_ENV);
        let (metrics_addr, bad_address) = resolve_metrics_addr(
            configured(metrics_configured.as_deref(), from_env.as_deref()),
            self.default_metrics_addr,
        );
        let config = ServerConfig {
            addr: address
                .parse()
                .map_err(|err| format!("invalid address {address:?}: {err}"))?,
            command_timeout: self.command_timeout,
            metrics_addr,
        };
        let metrics = AdapterMetrics::new(ENGINE, env!("CARGO_PKG_VERSION"));
        let server = ServerHandle::spawn(config, self.queue.clone(), metrics)
            .map_err(|err| format!("cannot listen on {address}: {err}"))?;
        let not_served = match server.metrics() {
            MetricsEndpoint::Listening(_) => None,
            MetricsEndpoint::Failed(reason) => Some(reason.clone()),
        };
        let problems: Vec<_> = bad_address.into_iter().chain(not_served).collect();
        let problem = (!problems.is_empty()).then(|| problems.join("; "));
        Ok((server, problem))
    }

    fn reset(&self, running: &mut Running) {
        running.mission = None;
        running.server.state().clear();
        running.server.dispatcher().cancel_all();
        // Last, so that no order whose failure was just reported is left in it.
        self.queue.clear();
    }

    /// Returns whether the mission script was loaded for the mission that ended. If
    /// not, the hook tells the user, as nothing else would.
    fn hook(&self, event: &str) -> Result<bool, String> {
        match event {
            "simulation_stop" => {
                if let Some(running) = self.running.lock().as_mut() {
                    self.reset(running);
                }
                Ok(self.script_loaded.swap(false, Ordering::Relaxed))
            }
            other => Err(format!("unknown hook event {other:?}")),
        }
    }
}

/// `var_os`, so that a value that is not UTF-8 fails to parse later instead of
/// being taken for unset.
fn env_value(name: &str) -> Option<String> {
    std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
}

/// The environment goes before the configuration file. An empty variable counts as
/// unset, so that a line like `MINERVA_LISTEN_ADDR=` in a service definition does
/// not stop the server from starting.
fn configured<'a>(from_file: Option<&'a str>, from_env: Option<&'a str>) -> Option<&'a str> {
    from_env.filter(|value| !value.is_empty()).or(from_file)
}

/// Builds the table `require("minerva_dcs")` returns.
pub fn open(lua: &Lua, adapter: Arc<Adapter>) -> mlua::Result<Table> {
    let module = lua.create_table()?;

    let a = adapter.clone();
    module.set(
        "script_loaded",
        lua.create_function(move |_, ()| {
            a.script_loaded.store(true, Ordering::Relaxed);
            Ok(())
        })?,
    )?;

    let a = adapter.clone();
    module.set(
        "mission_start",
        lua.create_function(move |lua, info: MissionInfo| {
            let started = a.mission_start(info).map_err(mlua::Error::runtime)?;
            let result = lua.create_table()?;
            result.set("address", started.address.to_string())?;
            result.set("wind_point", vec2(lua, started.wind_point)?)?;
            result.set("problems", started.problems)?;
            Ok(result)
        })?,
    )?;

    let a = adapter.clone();
    module.set(
        "begin_sweep",
        lua.create_function(move |_, items: usize| {
            a.with_mission(|_, mission| {
                mission.begin_sweep(items);
                Ok(())
            })
        })?,
    )?;

    let a = adapter.clone();
    module.set(
        "end_sweep",
        lua.create_function(move |_, ()| {
            a.with_mission(|_, mission| {
                mission.end_sweep();
                Ok(())
            })
        })?,
    )?;

    let a = adapter.clone();
    module.set(
        "groups",
        lua.create_function(
            move |lua, (batch, items, elapsed): (Vec<Value>, usize, f64)| {
                let (batch, problems) = decode_groups(batch, lua);
                a.with_mission(|server, mission| {
                    mission
                        .update(server.state(), &batch, items, elapsed)
                        .map_err(mlua::Error::runtime)
                })?;
                Ok(problems)
            },
        )?,
    )?;

    let a = adapter.clone();
    module.set(
        "born",
        lua.create_function(move |_, name: LuaString| {
            a.with_mission(|_, mission| {
                mission.born(&group_id(&name));
                Ok(())
            })
        })?,
    )?;

    let a = adapter.clone();
    module.set(
        "sim",
        lua.create_function(move |_, state: Table| {
            let abs_time = field(&state, "abs_time")?;
            let wind = field(&state, "wind")?;
            a.with_mission(|server, mission| {
                server
                    .state()
                    .set_simulation_state(proto::SimulationStateUpdate {
                        simulation_time: mission.unix_time(abs_time),
                        time_acceleration: 1.0,
                        weather: Some(model::weather(wind)),
                    });
                Ok(())
            })
        })?,
    )?;

    let a = adapter.clone();
    module.set(
        "airbases",
        lua.create_function(move |lua, airbases: Vec<Value>| {
            let (airbases, problems) = decode_each::<Airbase>(airbases, lua);
            a.with_mission(|server, _| {
                let locations = airbases.iter().filter_map(model::location).collect();
                server.state().set_locations(locations);
                Ok(problems)
            })
        })?,
    )?;

    let a = adapter.clone();
    module.set(
        "poll",
        lua.create_function(move |lua, (max, now, clock): (usize, f64, f64)| {
            a.with_mission(|server, mission| {
                let dispatcher = server.dispatcher();
                let orders = mission.poll(&a.queue, dispatcher, max, now, clock);
                let (orders, failed) = convert_each(orders, |order| {
                    let ticket = order.ticket;
                    order.into_lua(lua).map_err(|err| (ticket, err))
                });
                for (ticket, err) in failed {
                    mission.ack(dispatcher, ticket, Err(&err.to_string()));
                }
                Ok((orders, mission.slice()))
            })
        })?,
    )?;

    let a = adapter.clone();
    type PlanArgs = (u64, Option<GroupSnapshot>, Vec<f64>);
    module.set(
        "plan",
        lua.create_function(move |lua, (ticket, group, heights): PlanArgs| {
            a.with_mission(|server, mission| {
                let dispatcher = server.dispatcher();
                let Some(steps) = mission.plan(dispatcher, ticket, group.as_ref(), &heights) else {
                    return Ok(None);
                };
                // First, as it can fail and takes time.
                let steps = steps.into_lua(lua)?;
                let handed_over = mission.hand_over(dispatcher, ticket, Instant::now());
                Ok(handed_over.then_some(steps))
            })
        })?,
    )?;

    let a = adapter.clone();
    type AckArgs = (u64, bool, Option<LuaString>);
    module.set(
        "ack",
        lua.create_function(move |_, (ticket, ok, reason): AckArgs| {
            let reason = reason.map(|reason| text(&reason)).unwrap_or_default();
            let result = if ok { Ok(()) } else { Err(reason.as_str()) };
            a.with_mission(|server, mission| Ok(mission.ack(server.dispatcher(), ticket, result)))
        })?,
    )?;

    module.set(
        "hook",
        lua.create_function(move |_, event: String| {
            adapter.hook(&event).map_err(mlua::Error::runtime)
        })?,
    )?;

    Ok(module)
}

fn text(string: &LuaString) -> String {
    model::text(&string.as_bytes())
}

fn group_id(name: &LuaString) -> GroupId {
    text(name).into()
}

/// Converts what it can. One item that fails must not take the others with it.
fn convert_each<T, U, E>(
    items: Vec<T>,
    convert: impl FnMut(T) -> Result<U, E>,
) -> (Vec<U>, Vec<E>) {
    let mut converted = Vec::with_capacity(items.len());
    let mut failed = Vec::new();
    for result in items.into_iter().map(convert) {
        match result {
            Ok(item) => converted.push(item),
            Err(err) => failed.push(err),
        }
    }
    (converted, failed)
}

fn decode_each<T: FromLua>(items: Vec<Value>, lua: &Lua) -> (Vec<T>, Vec<String>) {
    convert_each(items, |item| {
        let name = name_of(&item).map(|name| model::text(&name));
        T::from_lua(item, lua).map_err(|err| describe(name.as_deref(), &err))
    })
}

fn decode_groups(batch: Vec<Value>, lua: &Lua) -> (Vec<Reading>, Vec<String>) {
    let mut problems = Vec::new();
    let (readings, nameless) = convert_each(batch, |item| {
        let name = name_of(&item).map(|name| model::text(&name));
        match (GroupSnapshot::from_lua(item, lua), name) {
            (Ok(snapshot), _) => Ok(Reading::Group(snapshot)),
            (Err(err), Some(name)) => {
                problems.push(describe(Some(&name), &err));
                Ok(Reading::Unreadable(name.into()))
            }
            (Err(err), None) => Err(describe(None, &err)),
        }
    });
    problems.extend(nameless);
    (readings, problems)
}

/// The name in a table that may otherwise be unusable.
fn name_of(item: &Value) -> Option<Vec<u8>> {
    let name: LuaString = item.as_table()?.raw_get("name").ok()?;
    Some(name.as_bytes().to_vec())
}

fn describe(name: Option<&str>, err: &mlua::Error) -> String {
    format!("cannot use {}: {err}", name.unwrap_or("something nameless"))
}

struct MissionInfo {
    theatre: String,
    year: i64,
    month: i64,
    day: i64,
    abs_time: f64,
    listen_address: Option<String>,
    metrics_address: Option<String>,
    airbases: Vec<Airbase>,
    /// Positions of all units, for the bounds of the world.
    units: Vec<Vec3>,
    /// What was wrong with the airbases and units left out above.
    problems: Vec<String>,
}

fn table(value: Value, lua: &Lua) -> mlua::Result<Table> {
    Table::from_lua(value, lua)
}

/// Names the field in the error: without it, all the log would say is that
/// something was nil. Not mlua's own context, of which only the outermost is kept.
fn field<T: FromLua>(table: &Table, name: &str) -> mlua::Result<T> {
    table
        .get(name)
        .map_err(|err| mlua::Error::runtime(format!("field {name:?}: {err}")))
}

impl FromLua for MissionInfo {
    fn from_lua(value: Value, lua: &Lua) -> mlua::Result<Self> {
        let info = table(value, lua)?;
        let (airbases, mut problems) = decode_each(field(&info, "airbases")?, lua);
        let (units, unit_problems) = decode_each(field(&info, "units")?, lua);
        problems.extend(unit_problems);
        Ok(Self {
            theatre: text(&field(&info, "theatre")?),
            year: field(&info, "year")?,
            month: field(&info, "month")?,
            day: field(&info, "day")?,
            abs_time: field(&info, "abs_time")?,
            listen_address: field(&info, "listen_address")?,
            // Not an error of the mission, whatever it is.
            metrics_address: match field(&info, "metrics_address")? {
                Value::Nil => None,
                Value::String(address) => Some(text(&address)),
                other => Some(other.type_name().to_string()),
            },
            airbases,
            units,
            problems,
        })
    }
}

impl FromLua for Vec3 {
    fn from_lua(value: Value, lua: &Lua) -> mlua::Result<Self> {
        let vec = table(value, lua)?;
        Ok(Self {
            x: field(&vec, "x")?,
            y: field(&vec, "y")?,
            z: field(&vec, "z")?,
        })
    }
}

impl FromLua for Airbase {
    fn from_lua(value: Value, lua: &Lua) -> mlua::Result<Self> {
        let airbase = table(value, lua)?;
        Ok(Self {
            name: text(&field(&airbase, "name")?),
            category: field(&airbase, "category")?,
            coalition: field(&airbase, "coalition")?,
            position: field(&airbase, "position")?,
        })
    }
}

impl FromLua for UnitSnapshot {
    fn from_lua(value: Value, lua: &Lua) -> mlua::Result<Self> {
        let unit = table(value, lua)?;
        Ok(Self {
            name: text(&field(&unit, "name")?).into(),
            type_name: text(&field(&unit, "type")?),
            position: field(&unit, "position")?,
            forward: field(&unit, "forward")?,
            velocity: field(&unit, "velocity")?,
            life: field(&unit, "life")?,
            full_life: field(&unit, "full_life")?,
            fuel: field(&unit, "fuel")?,
            is_player: field(&unit, "is_player")?,
            is_infantry: field(&unit, "is_infantry")?,
            in_air: field(&unit, "in_air")?,
        })
    }
}

impl FromLua for GroupSnapshot {
    fn from_lua(value: Value, lua: &Lua) -> mlua::Result<Self> {
        let group = table(value, lua)?;
        // Set by the script when it could not read the group itself.
        if let Some(problem) = field::<Option<LuaString>>(&group, "problem")? {
            return Err(mlua::Error::runtime(text(&problem)));
        }
        let category = Category::try_from(field::<i64>(&group, "category")?);
        Ok(Self {
            name: field::<LuaString>(&group, "name")?.as_bytes().to_vec(),
            coalition: field(&group, "coalition")?,
            category: category.map_err(mlua::Error::runtime)?,
            units: field(&group, "units")?,
        })
    }
}

/// A DCS Vec2: `x` north, `y` east.
fn vec2(lua: &Lua, at: Planar) -> mlua::Result<Table> {
    lua.create_table_from([("x", at.north), ("y", at.east)])
}

impl IntoLua for Assignment {
    fn into_lua(self, lua: &Lua) -> mlua::Result<Value> {
        let assignment = lua.create_table()?;
        assignment.set("ticket", self.ticket)?;
        assignment.set("group", lua.create_string(&self.group)?)?;
        // One by one: collecting them first would keep a Lua stack slot for each.
        let points = lua.create_table()?;
        for point in self.points {
            points.push(vec2(lua, point)?)?;
        }
        assignment.set("points", points)?;
        assignment.into_lua(lua)
    }
}

impl IntoLua for Step {
    fn into_lua(self, lua: &Lua) -> mlua::Result<Value> {
        let (method, argument) = self.call();
        let step = lua.create_table()?;
        step.set("method", method)?;
        step.set("argument", argument)?;
        step.into_lua(lua)
    }
}

impl IntoLua for &Node {
    fn into_lua(self, lua: &Lua) -> mlua::Result<Value> {
        match self {
            Node::Bool(value) => value.into_lua(lua),
            Node::Number(value) => value.into_lua(lua),
            Node::Text(value) => value.into_lua(lua),
            Node::Table(fields) => lua
                .create_table_from(fields.iter().map(|(name, value)| (*name, value)))?
                .into_lua(lua),
            Node::List(items) => lua.create_sequence_from(items)?.into_lua(lua),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_overrides_the_configured_address() {
        assert_eq!(configured(None, None), None);
        assert_eq!(configured(Some("a"), None), Some("a"));
        assert_eq!(configured(Some("a"), Some("")), Some("a"));
        assert_eq!(configured(Some("a"), Some("b")), Some("b"));
        assert_eq!(configured(None, Some("b")), Some("b"));
    }

    #[test]
    fn the_adapter_is_shared_by_the_process() {
        assert!(Arc::ptr_eq(&global(), &global()));
    }

    #[test]
    fn one_failed_conversion_leaves_the_others_alone() {
        let halve = |n: i32| if n % 2 == 0 { Ok(n / 2) } else { Err(n) };
        assert_eq!(convert_each(vec![2, 3, 4], halve), (vec![1, 2], vec![3]));
    }
}
