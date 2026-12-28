//! The functions Lua calls. Decodes their arguments, forwards to [`Mission`] and
//! encodes the result; anything wrong becomes a Lua error, which the scripts
//! catch and log.

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use minerva_server::{GroupId, ServerConfig, ServerHandle, SimulationInfo, proto};
use mlua::{ErrorContext, FromLua, IntoLua, Lua, LuaString, Table, Value};
use parking_lot::Mutex;

use crate::geo;
use crate::mission::{Assignment, Mission};
use crate::model::{self, Airbase, Category, GroupSnapshot, UnitSnapshot, Vec3};
use crate::queue::OrderQueue;
use crate::tasks::{Node, Step};

/// Overrides the address in the configuration file, as for the Arma 3 adapter.
const LISTEN_ADDR_ENV: &str = "MINERVA_LISTEN_ADDR";

const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:50051";

/// The server and the running mission. DCS gives every mission a Lua state of its
/// own while the server should outlive them, so this belongs to the process.
pub struct Adapter {
    command_timeout: Duration,
    /// Separate from `running`: the gRPC threads fill it while they hold the
    /// dispatcher's lock, which the simulation thread takes while it holds
    /// `running`.
    queue: Arc<OrderQueue>,
    running: Mutex<Option<Running>>,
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
        .get_or_init(|| Arc::new(Adapter::new(ServerConfig::default().command_timeout)))
        .clone()
}

impl Adapter {
    pub fn new(command_timeout: Duration) -> Self {
        Self {
            command_timeout,
            queue: Arc::new(OrderQueue::new(command_timeout)),
            running: Mutex::new(None),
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
    fn mission_start(&self, info: MissionInfo) -> Result<SocketAddr, String> {
        let midnight = model::midnight(info.year, info.month, info.day)?;
        let airbases = info.airbases.iter().map(|airbase| airbase.position);
        let points = airbases.chain(info.units).map(|position| {
            let at = position.planar();
            [at.east, at.north]
        });
        let world_bounds = geo::world_bounds(points)?;
        let mission = Mission::new(midnight);

        let mut guard = self.running.lock();
        let running = match guard.take() {
            Some(running) => guard.insert(running),
            None => guard.insert(Running {
                server: self.spawn_server(info.listen_address)?,
                mission: None,
            }),
        };
        self.reset(running);
        let state = running.server.state();
        state.set_locations(info.airbases.iter().filter_map(model::location).collect());
        state.set_simulation_info(SimulationInfo {
            engine: "dcs".to_string(),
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
        Ok(running.server.local_addr())
    }

    fn spawn_server(&self, configured: Option<String>) -> Result<ServerHandle, String> {
        // `var_os`, so that a value that is not UTF-8 fails to parse below
        // instead of being taken for unset.
        let from_env = std::env::var_os(LISTEN_ADDR_ENV);
        let from_env = from_env.as_deref().map(|value| value.to_string_lossy());
        let address = listen_address(configured.as_deref(), from_env.as_deref());
        let config = ServerConfig {
            addr: address
                .parse()
                .map_err(|err| format!("invalid address {address:?}: {err}"))?,
            command_timeout: self.command_timeout,
        };
        ServerHandle::spawn(config, self.queue.clone())
            .map_err(|err| format!("cannot listen on {address}: {err}"))
    }

    fn reset(&self, running: &mut Running) {
        running.mission = None;
        running.server.state().clear();
        running.server.dispatcher().cancel_all();
        // Last, so that no order whose failure was just reported is left in it.
        self.queue.clear();
    }

    fn hook(&self, event: &str) -> Result<(), String> {
        match event {
            "simulation_stop" => {
                if let Some(running) = self.running.lock().as_mut() {
                    self.reset(running);
                }
                Ok(())
            }
            other => Err(format!("unknown hook event {other:?}")),
        }
    }
}

/// An empty variable counts as unset, so that a line like `MINERVA_LISTEN_ADDR=`
/// in a service definition does not stop the server from starting.
fn listen_address<'a>(configured: Option<&'a str>, from_env: Option<&'a str>) -> &'a str {
    from_env
        .filter(|address| !address.is_empty())
        .or(configured)
        .unwrap_or(DEFAULT_LISTEN_ADDR)
}

/// Builds the table `require("minerva_dcs")` returns.
pub fn open(lua: &Lua, adapter: Arc<Adapter>) -> mlua::Result<Table> {
    let module = lua.create_table()?;

    let a = adapter.clone();
    module.set(
        "mission_start",
        lua.create_function(move |_, info: MissionInfo| {
            let address = a.mission_start(info).map_err(mlua::Error::runtime)?;
            Ok(address.to_string())
        })?,
    )?;

    let a = adapter.clone();
    module.set(
        "roster",
        lua.create_function(move |_, names: Vec<LuaString>| {
            let present = names.iter().map(group_id).collect();
            a.with_mission(|_, mission| Ok(mission.roster(&present)))
        })?,
    )?;

    let a = adapter.clone();
    module.set(
        "groups",
        lua.create_function(move |_, (batch, elapsed): (Vec<GroupSnapshot>, f64)| {
            a.with_mission(|server, mission| {
                mission
                    .update(server.state(), &batch, elapsed)
                    .map_err(mlua::Error::runtime)
            })
        })?,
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
        lua.create_function(move |_, airbases: Vec<Airbase>| {
            a.with_mission(|server, _| {
                let locations = airbases.iter().filter_map(model::location).collect();
                server.state().set_locations(locations);
                Ok(())
            })
        })?,
    )?;

    let a = adapter.clone();
    module.set(
        "poll",
        lua.create_function(move |_, (max, now): (usize, f64)| {
            a.with_mission(|server, mission| {
                Ok(mission.poll(&a.queue, server.dispatcher(), max, now))
            })
        })?,
    )?;

    let a = adapter.clone();
    type PlanArgs = (u64, Option<GroupSnapshot>, Vec<f64>);
    module.set(
        "plan",
        lua.create_function(move |_, (ticket, group, heights): PlanArgs| {
            a.with_mission(|server, mission| {
                Ok(mission.plan(server.dispatcher(), ticket, group.as_ref(), &heights))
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

struct MissionInfo {
    theatre: String,
    year: i64,
    month: i64,
    day: i64,
    abs_time: f64,
    listen_address: Option<String>,
    airbases: Vec<Airbase>,
    /// Positions of all units, for the bounds of the world.
    units: Vec<Vec3>,
}

fn table(value: Value, lua: &Lua) -> mlua::Result<Table> {
    Table::from_lua(value, lua)
}

/// Names the field in the error: without it, all the log would say is that
/// something was nil.
fn field<T: FromLua>(table: &Table, name: &str) -> mlua::Result<T> {
    table
        .get(name)
        .with_context(|_| format!("field {name:?} is unusable"))
}

impl FromLua for MissionInfo {
    fn from_lua(value: Value, lua: &Lua) -> mlua::Result<Self> {
        let info = table(value, lua)?;
        Ok(Self {
            theatre: text(&field(&info, "theatre")?),
            year: field(&info, "year")?,
            month: field(&info, "month")?,
            day: field(&info, "day")?,
            abs_time: field(&info, "abs_time")?,
            listen_address: field(&info, "listen_address")?,
            airbases: field(&info, "airbases")?,
            units: field(&info, "units")?,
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
        let category = Category::try_from(field::<i64>(&group, "category")?);
        Ok(Self {
            name: field::<LuaString>(&group, "name")?.as_bytes().to_vec(),
            coalition: field(&group, "coalition")?,
            category: category.map_err(mlua::Error::runtime)?,
            units: field(&group, "units")?,
        })
    }
}

impl IntoLua for Assignment {
    fn into_lua(self, lua: &Lua) -> mlua::Result<Value> {
        let assignment = lua.create_table()?;
        assignment.set("ticket", self.ticket)?;
        assignment.set("group", lua.create_string(&self.group)?)?;
        let points = self
            .points
            .iter()
            .map(|point| lua.create_table_from([("x", point.north), ("y", point.east)]))
            .collect::<mlua::Result<Vec<_>>>()?;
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
        assert_eq!(listen_address(None, None), DEFAULT_LISTEN_ADDR);
        assert_eq!(listen_address(Some("a"), None), "a");
        assert_eq!(listen_address(Some("a"), Some("")), "a");
        assert_eq!(listen_address(Some("a"), Some("b")), "b");
        assert_eq!(listen_address(None, Some("b")), "b");
    }

    #[test]
    fn the_adapter_is_shared_by_the_process() {
        assert!(Arc::ptr_eq(&global(), &global()));
    }
}
