//! Loads the built module the way DCS does: into Lua states of a `lua.dll` that is
//! not ours, through the installed scripts, with states coming and going while the
//! server runs. DCS itself is the mock of the adapter's other tests, so this shows
//! that the package works in a Windows process, not that it works in the game.
//!
//! Ignored by default because it needs a Lua library and an installed package:
//! see `dcs/AGENTS.md`. Also runs on Linux, which pins nothing.

use std::ffi::{CStr, CString, OsString, c_char, c_int, c_void};
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::time::Duration;

use libloading::Library;
use minerva_server::proto::command_service_client::CommandServiceClient;
use minerva_server::proto::send_command_request::Command;
use minerva_server::proto::simulation_service_client::SimulationServiceClient;
use minerva_server::proto::{
    CommandResult, GetSimulationInfoRequest, SendCommandRequest, StopCommand,
};
use tokio::runtime::Runtime;

const MOCK: &str = include_str!("../../tests/common/dcs_mock.lua");
const HOOK_MOCK: &str = include_str!("../../tests/common/dcs_hook_mock.lua");
const MODULE: &str = "minerva_dcs.dll";

fn expect<T, E: Debug>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(err) => panic!("unexpected error: {err:?}"),
    }
}

fn folder_from_env(name: &str) -> PathBuf {
    match std::env::var_os(name) {
        Some(value) => PathBuf::from(value),
        None => panic!("{name} is not set, see dcs/AGENTS.md"),
    }
}

/// What differs between the platforms about loading libraries.
#[cfg(windows)]
mod platform {
    use super::*;

    pub fn load_lua(path: &Path) -> Library {
        // SAFETY: a stock Lua has no initialisation that could go wrong.
        expect(unsafe { Library::new(path) })
    }

    pub fn is_loaded(name: &str) -> bool {
        libloading::os::windows::Library::open_already_loaded(name).is_ok()
    }

    /// The module has to see to it itself.
    pub fn keep_loaded(_module: &Path) {}
}

#[cfg(unix)]
mod platform {
    use super::*;
    use libloading::os::unix::{Library as UnixLibrary, RTLD_GLOBAL, RTLD_NOW};

    pub fn load_lua(path: &Path) -> Library {
        // The module does not name the library its Lua comes from, as on Windows.
        // SAFETY: a stock Lua has no initialisation that could go wrong.
        expect(unsafe { UnixLibrary::open(Some(path), RTLD_NOW | RTLD_GLOBAL) }).into()
    }

    pub fn is_loaded(_name: &str) -> bool {
        true // see to it by `keep_loaded`
    }

    pub fn keep_loaded(module: &Path) {
        // SAFETY: what Lua is about to do anyway.
        std::mem::forget(expect(unsafe { Library::new(module) }));
    }
}

type RawState = *mut c_void;

/// The few functions of the C API that running a script takes.
struct Lua {
    new_state: unsafe extern "C-unwind" fn() -> RawState,
    open_libs: unsafe extern "C-unwind" fn(RawState),
    load_buffer:
        unsafe extern "C-unwind" fn(RawState, *const c_char, usize, *const c_char) -> c_int,
    pcall: unsafe extern "C-unwind" fn(RawState, c_int, c_int, c_int) -> c_int,
    to_string: unsafe extern "C-unwind" fn(RawState, c_int, *mut usize) -> *const c_char,
    set_top: unsafe extern "C-unwind" fn(RawState, c_int),
    close: unsafe extern "C-unwind" fn(RawState),
}

impl Lua {
    fn load(path: &Path) -> Self {
        // Stays for good, as it does in DCS.
        let library: &'static Library = Box::leak(Box::new(platform::load_lua(path)));
        // SAFETY: the signatures are those of the Lua 5.1 reference manual.
        unsafe {
            Self {
                new_state: *expect(library.get(b"luaL_newstate")),
                open_libs: *expect(library.get(b"luaL_openlibs")),
                load_buffer: *expect(library.get(b"luaL_loadbuffer")),
                pcall: *expect(library.get(b"lua_pcall")),
                to_string: *expect(library.get(b"lua_tolstring")),
                set_top: *expect(library.get(b"lua_settop")),
                close: *expect(library.get(b"lua_close")),
            }
        }
    }

    fn state(&self) -> State<'_> {
        // SAFETY: a new state is valid until `State` closes it.
        let raw = unsafe {
            let raw = (self.new_state)();
            assert!(!raw.is_null());
            (self.open_libs)(raw);
            raw
        };
        State { lua: self, raw }
    }
}

struct State<'a> {
    lua: &'a Lua,
    raw: RawState,
}

impl Drop for State<'_> {
    fn drop(&mut self) {
        // SAFETY: closed only here. This is where Lua unloads the module.
        unsafe { (self.lua.close)(self.raw) }
    }
}

impl State<'_> {
    /// Runs `code` and returns its result, which has to be a string or nothing.
    fn run(&self, name: &str, code: &str) -> String {
        let chunk = expect(CString::new(format!("@{name}")));
        // SAFETY: `raw` is a valid state used by this thread only, the strings
        // outlive the calls, and the result is copied before it leaves the stack.
        unsafe {
            let mut status =
                (self.lua.load_buffer)(self.raw, code.as_ptr().cast(), code.len(), chunk.as_ptr());
            if status == 0 {
                status = (self.lua.pcall)(self.raw, 0, 1, 0);
            }
            let text = (self.lua.to_string)(self.raw, -1, std::ptr::null_mut());
            let text = if text.is_null() {
                String::new()
            } else {
                CStr::from_ptr(text).to_string_lossy().into_owned()
            };
            (self.lua.set_top)(self.raw, 0);
            assert_eq!(status, 0, "{name}: {text}");
            text
        }
    }

    fn eval(&self, code: &str) -> String {
        self.run("test", code)
    }

    fn run_file(&self, path: &Path) {
        self.run(
            &path.display().to_string(),
            &expect(std::fs::read_to_string(path)),
        );
    }
}

/// Where `install.ps1` has put everything.
struct Installation {
    dcs: PathBuf,
    saved_games: PathBuf,
}

impl Installation {
    /// What `lfs.writedir()` returns: with a separator at the end.
    fn writedir(&self) -> OsString {
        self.saved_games.join("").into_os_string()
    }

    fn lua_writedir(&self) -> String {
        format!("[[{}]]", self.writedir().to_string_lossy())
    }

    fn hook<'a>(&self, lua: &'a Lua) -> State<'a> {
        let state = lua.state();
        state.run("dcs_hook_mock.lua", HOOK_MOCK);
        let writedir = self.lua_writedir();
        state.eval(&format!("lfs.writedir = function() return {writedir} end"));
        state.run_file(&self.saved_games.join("Scripts/Hooks/minerva-hook.lua"));
        assert_eq!(state.eval("return table.concat(logged, '\\n')"), "");
        state
    }

    /// A mission with one group of tanks, a few seconds in.
    fn mission<'a>(&self, lua: &'a Lua, group: &str) -> State<'a> {
        let state = lua.state();
        state.run("dcs_mock.lua", MOCK);
        state.eval(&format!(
            "mock.folder = {}
            mock.add_airbase{{ name = 'Batumi', category = 0, coalition = 2, x = 0, y = 10, z = 0 }}
            mock.add_group{{ name = '{group}', category = 2 }}",
            self.lua_writedir()
        ));
        state.run_file(&self.dcs.join("Scripts/MissionScripting.lua"));
        let left = state.eval(
            "return tostring(os) .. tostring(io) .. tostring(lfs) .. tostring(require)
                .. tostring(package)",
        );
        assert_eq!(left, "nilnilnilnilnil", "the sanitise block has to run");
        for _ in 0..50 {
            advance(&state);
        }
        state
    }
}

fn advance(mission: &State) {
    mission.eval("mock.advance(0.1)");
    let problems = mission.eval(
        "local found = {}
        for _, line in ipairs(mock.log) do
            if line.level == 'error' then found[#found + 1] = line.text end
        end
        for _, failure in ipairs(mock.failures) do found[#found + 1] = failure end
        return table.concat(found, '\\n')",
    );
    assert_eq!(problems, "");
}

fn address(mission: &State) -> String {
    mission.eval("return mock.log[1].text:match('listening on (.+)')")
}

fn world(runtime: &Runtime, address: &str) -> Result<String, tonic::Code> {
    let url = format!("http://{address}");
    runtime.block_on(async {
        let mut client = expect(SimulationServiceClient::connect(url).await);
        match client
            .get_simulation_info(GetSimulationInfoRequest {})
            .await
        {
            Ok(response) => Ok(response.into_inner().info.unwrap_or_default().world_name),
            Err(status) => Err(status.code()),
        }
    })
}

/// Sends a Stop over gRPC while the mission runs, and has the group carry it out.
fn stop_group(runtime: &Runtime, mission: &State, address: &str, group: &str) {
    let url = format!("http://{address}");
    let request = SendCommandRequest {
        command: Some(Command::Stop(StopCommand {
            group_id: group.to_string(),
        })),
    };
    let sent = runtime.spawn(async move {
        let mut client = expect(CommandServiceClient::connect(url).await);
        expect(client.send_command(request).await).into_inner()
    });
    while !sent.is_finished() {
        advance(mission);
        std::thread::sleep(Duration::from_millis(2));
    }
    let response = expect(runtime.block_on(sent));
    assert_eq!(response.result(), CommandResult::Success, "{response:?}");
    assert_eq!(
        mission.eval("return mock.calls[1].group .. ' ' .. mock.calls[1].argument.id"),
        format!("{group} Hold")
    );
}

#[test]
#[ignore = "needs a Lua library and an installed package, see dcs/AGENTS.md"]
fn the_installed_package_survives_mission_restarts() {
    let installation = Installation {
        dcs: folder_from_env("MINERVA_TEST_DCS"),
        saved_games: folder_from_env("MINERVA_TEST_SAVED_GAMES"),
    };
    let lua = Lua::load(&folder_from_env("MINERVA_TEST_LUA"));
    // MissionScripting.lua loads files relative to the DCS folder.
    expect(std::env::set_current_dir(&installation.dcs));
    platform::keep_loaded(
        &installation
            .saved_games
            .join("Scripts/Minerva")
            .join(MODULE),
    );
    let runtime = expect(Runtime::new());

    let hook = installation.hook(&lua);
    let mission = installation.mission(&lua, "First");
    let server = address(&mission);
    assert_eq!(world(&runtime, &server), Ok("Caucasus".to_string()));
    stop_group(&runtime, &mission, &server, "First");

    // An error in Rust passes through a Lua library that is not ours.
    let problem = hook.eval(
        "local ok, problem = pcall(require('minerva_dcs').hook, 'nonsense')
        return tostring(ok) .. ' ' .. tostring(problem)",
    );
    assert!(problem.starts_with("false "), "{problem}");
    assert!(problem.contains("unknown hook event"), "{problem}");

    // The hook's state reaches the server the mission's state has started, so both
    // share one copy of the module.
    hook.eval("callbacks.onSimulationStop()");
    drop(mission);
    let stopped = Err(tonic::Code::Unavailable);
    assert_eq!(world(&runtime, &server), stopped);

    let mission = installation.mission(&lua, "Second");
    assert_eq!(address(&mission), server);
    stop_group(&runtime, &mission, &server, "Second");
    hook.eval("callbacks.onSimulationStop()");
    assert_eq!(hook.eval("return table.concat(logged, '\\n')"), "");

    // Now no Lua state holds on to the module any more.
    drop(mission);
    drop(hook);
    assert!(platform::is_loaded(MODULE), "the module was unloaded");
    assert_eq!(world(&runtime, &server), stopped);

    let mission = installation.mission(&lua, "Third");
    assert_eq!(address(&mission), server);
    stop_group(&runtime, &mission, &server, "Third");
    drop(mission);
    // The process now ends with the server still running, as DCS does.
}
