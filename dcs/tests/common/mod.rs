//! Runs the scripts DCS would load against a mock of DCS, see `dcs_mock.lua`.

// Shared by several test binaries and the benchmark, none of which use all of it.
#![allow(dead_code)]

pub mod coverage;

use std::fmt::Debug;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::time::Duration;

use minerva_dcs_adapter::bridge::{self, Adapter};
use mlua::{Lua, Table};

pub const MISSION: &str = include_str!("../../lua/minerva-mission.lua");
pub const HOOK: &str = include_str!("../../lua/minerva-hook.lua");
const MOCK: &str = include_str!("dcs_mock.lua");
const HOOK_MOCK: &str = include_str!("dcs_hook_mock.lua");

/// What MissionScripting.lua does after it loaded the adapter's script.
const SANITISE: &str = "os, io, lfs, require, package = nil, nil, nil, nil, nil";

/// Reading an undefined global is as much of a mistake as an unknown method.
const STRICT_GLOBALS: &str = r#"
    setmetatable(_G, { __index = function(_, name)
        mock.failures[#mock.failures + 1] = "undefined global " .. tostring(name)
    end })
"#;

/// One airdrome, so that the world has bounds.
pub const EMPTY_MAP: &str = r#"
    mock.add_airbase{ name = "Batumi", category = 0, coalition = 2, x = -355000, y = 10, z = 617000 }
"#;

pub fn expect<T, E: Debug>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(err) => panic!("unexpected error: {err:?}"),
    }
}

pub fn expect_some<T>(value: Option<T>) -> T {
    match value {
        Some(value) => value,
        None => panic!("expected Some, got None"),
    }
}

/// Instead of the default address for metrics, which only one test could have.
pub const ANY_PORT: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

/// An adapter with the timeout the server uses by default.
pub fn adapter() -> Arc<Adapter> {
    Arc::new(Adapter::new(Duration::from_secs(5), ANY_PORT))
}

/// A "Saved Games\DCS" of our own, with `config` as the adapter's configuration.
pub fn saved_games(config: Option<&str>) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let unique = format!(
        "dcs-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(unique);
    let scripts = folder.join("Scripts/Minerva");
    expect(std::fs::create_dir_all(&scripts));
    if let Some(config) = config {
        expect(std::fs::write(scripts.join("minerva-config.lua"), config));
    }
    folder
}

/// An address nothing listens on, for when a test has to know it beforehand. Each
/// has an IP address of its own: on 127.0.0.1, a test that runs at the same time and
/// asks for any port could be given this one.
pub fn free_addr() -> SocketAddr {
    static NEXT: AtomicU8 = AtomicU8::new(1);
    let ip = Ipv4Addr::new(127, 0, 1, NEXT.fetch_add(1, Ordering::Relaxed));
    let listener = expect(std::net::TcpListener::bind((ip, 0)));
    expect(listener.local_addr())
}

/// The metrics served at `addr`.
pub fn scrape(addr: SocketAddr) -> String {
    use std::io::{Read, Write};

    let mut connection = expect(std::net::TcpStream::connect(addr));
    let request = format!("GET /metrics HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    expect(connection.write_all(request.as_bytes()));
    let mut response = String::new();
    expect(connection.read_to_string(&mut response));
    response
}

pub fn any_port() -> PathBuf {
    saved_games(Some("listen_address = '127.0.0.1:0'"))
}

pub fn provide_module(lua: &Lua, adapter: &Arc<Adapter>) {
    let adapter = adapter.clone();
    let open = expect(lua.create_function(move |lua, ()| bridge::open(lua, adapter.clone())));
    let package: Table = expect(lua.globals().get("package"));
    let preload: Table = expect(package.get("preload"));
    expect(preload.set("minerva_dcs", open));
}

/// A running mission: one mission scripting environment and the engine behind it.
pub struct Sim {
    pub lua: Lua,
}

impl Sim {
    /// Loads a mission whose content `scenario` creates through `mock`.
    pub fn new(adapter: &Arc<Adapter>, folder: &Path, scenario: &str) -> Self {
        let sim = Self::prepare(folder, scenario);
        sim.provide(adapter);
        sim.load_scripts();
        sim
    }

    /// Everything up to the point where MissionScripting.lua runs.
    pub fn prepare(folder: &Path, scenario: &str) -> Self {
        let lua = Lua::new();
        expect(lua.load(MOCK).set_name("@dcs_mock.lua").exec());
        let mock: Table = expect(lua.globals().get("mock"));
        expect(mock.set("folder", format!("{}/", folder.display())));
        let sleep = expect(lua.create_function(|_, seconds: f64| {
            std::thread::sleep(Duration::from_secs_f64(seconds));
            Ok(())
        }));
        expect(mock.set("sleep", sleep));
        expect(lua.load(scenario).set_name("@scenario").exec());
        Self { lua }
    }

    pub fn provide(&self, adapter: &Arc<Adapter>) {
        provide_module(&self.lua, adapter);
    }

    pub fn load_scripts(&self) {
        self.exec(STRICT_GLOBALS);
        let script = self.lua.load(MISSION).set_name("@minerva-mission.lua");
        expect(script.exec());
        self.exec(SANITISE);
    }

    pub fn exec(&self, code: &str) {
        expect(self.lua.load(code).exec());
    }

    pub fn eval<T: mlua::FromLuaMulti>(&self, code: &str) -> T {
        expect(self.lua.load(code).eval())
    }

    /// Runs the mission for `seconds` in steps of a tick, without checking what
    /// came of it.
    pub fn run_unchecked(&self, seconds: f64) {
        let mock: Table = expect(self.lua.globals().get("mock"));
        let advance: mlua::Function = expect(mock.get("advance"));
        for _ in 0..(seconds * 10.0).round() as usize {
            expect(advance.call::<()>(0.1));
        }
    }

    /// Lets `seconds` pass at once, as after a stall.
    pub fn jump(&self, seconds: f64) {
        self.exec(&format!("mock.advance({seconds})"));
        self.assert_clean();
    }

    pub fn run(&self, seconds: f64) {
        self.run_unchecked(seconds);
        self.assert_clean();
    }

    /// Long enough for the adapter to start and see every group once.
    pub fn settle(&self) {
        self.run(5.0);
    }

    fn assert_clean(&self) {
        let failures: Vec<String> = self.eval("return mock.failures");
        assert!(failures.is_empty(), "{failures:#?}");
        let errors = self.errors();
        assert!(errors.is_empty(), "{errors:#?}");
    }

    pub fn errors(&self) -> Vec<String> {
        self.logged("error")
    }

    fn logged(&self, level: &str) -> Vec<String> {
        self.eval(&format!(
            r#"
            local found = {{}}
            for _, line in ipairs(mock.log) do
                if line.level == "{level}" then found[#found + 1] = line.text end
            end
            return found
            "#
        ))
    }

    /// Where the adapter logged that it listens.
    pub fn url(&self) -> String {
        let lines = self.logged("info");
        let line = expect_some(lines.first());
        let address = expect_some(line.strip_prefix("[minerva] gRPC listening on "));
        format!("http://{address}")
    }
}

/// Starts the environment DCS runs hooks in, which outlives missions.
pub fn hook_environment(adapter: &Arc<Adapter>) -> Lua {
    let lua = bare_hook_environment();
    provide_module(&lua, adapter);
    run_hook(&lua);
    lua
}

pub fn bare_hook_environment() -> Lua {
    let lua = Lua::new();
    expect(lua.load(HOOK_MOCK).set_name("@dcs_hook_mock.lua").exec());
    lua
}

pub fn run_hook(lua: &Lua) {
    expect(lua.load(HOOK).set_name("@minerva-hook.lua").exec());
}

pub fn simulation_stop(hook: &Lua) {
    expect(hook.load("callbacks.onSimulationStop()").exec());
}

/// What the hook script has written to dcs.log.
pub fn hook_log(hook: &Lua) -> Vec<String> {
    expect(hook.load("return logged").eval())
}

/// Sends a Stop from a thread that has no runtime, and expects it to succeed.
pub fn send_stop(url: String, group: &str) {
    use minerva_server::proto::command_service_client::CommandServiceClient;
    use minerva_server::proto::send_command_request::Command;
    use minerva_server::proto::{CommandResult, SendCommandRequest, StopCommand};

    let runtime = expect(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build(),
    );
    let command = Command::Stop(StopCommand {
        group_id: group.to_string(),
    });
    let request = SendCommandRequest {
        command: Some(command),
    };
    let response = runtime.block_on(async {
        let mut client = expect(CommandServiceClient::connect(url).await);
        expect(client.send_command(request).await).into_inner()
    });
    assert_eq!(response.result(), CommandResult::Success, "{response:?}");
}
