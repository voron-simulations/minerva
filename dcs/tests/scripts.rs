//! The shipped Lua files on their own: how they fail, and how much of them the
//! tests run.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

mod common;

use common::{
    EMPTY_MAP, HOOK, MISSION, Sim, adapter, any_port, coverage, expect, hook_environment,
    saved_games,
};

fn failed_start(config: &str) -> Sim {
    let sim = Sim::new(&adapter(), &saved_games(Some(config)), EMPTY_MAP);
    sim.run_unchecked(2.0);
    sim
}

#[test]
fn a_missing_module_is_logged_and_leaves_the_rest_of_dcs_alone() {
    let sim = Sim::prepare(&any_port(), EMPTY_MAP);
    // Would fail here if the error got out, and DCS would not sanitise.
    sim.load_scripts();
    let errors = sim.errors();
    assert!(
        errors[0].starts_with("[minerva] not started:"),
        "{errors:?}"
    );
    assert!(errors[0].contains("minerva_dcs"), "{errors:?}");
    assert_eq!(sim.eval::<usize>("return mock.timer_count()"), 0);
}

#[test]
fn a_broken_configuration_is_an_error_rather_than_the_default() {
    let sim = failed_start("listen_address =");
    assert!(sim.errors()[0].contains("minerva-config.lua"));
    let sim = failed_start("listen_address = 'nonsense'");
    assert!(sim.errors()[0].contains("invalid address \"nonsense\""));
}

#[test]
fn the_configuration_cannot_reach_anything() {
    let sim = failed_start("os.exit()");
    assert!(sim.errors()[0].contains("index global 'os'"));
}

#[test]
fn a_mission_without_anything_on_the_map_does_not_start() {
    let sim = Sim::new(&adapter(), &any_port(), "");
    sim.run_unchecked(2.0);
    assert!(sim.errors()[0].contains("no airbase or unit"));
}

#[test]
fn problems_in_the_hook_are_logged() {
    let hook = common::bare_hook_environment();
    common::run_hook(&hook);
    let logged = common::hook_log(&hook);
    assert!(
        logged[0].starts_with("MINERVA error hook not installed"),
        "{logged:?}"
    );
}

#[test]
fn the_hook_notices_that_the_mission_script_never_ran() {
    let adapter = adapter();
    let hook = hook_environment(&adapter);
    let sim = Sim::new(&adapter, &any_port(), EMPTY_MAP);
    common::simulation_stop(&hook);
    assert!(common::hook_log(&hook).is_empty(), "it did run");
    drop(sim);

    // A DCS update has removed the line from MissionScripting.lua.
    common::simulation_stop(&hook);
    let logged = common::hook_log(&hook);
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(logged[0].contains("install.ps1"), "{logged:?}");
}

#[test]
fn a_script_that_ran_but_could_not_start_is_no_reason_to_reinstall() {
    let adapter = adapter();
    let hook = hook_environment(&adapter);
    let folder = saved_games(Some("listen_address = 'nonsense'"));
    Sim::new(&adapter, &folder, EMPTY_MAP).run_unchecked(2.0);
    common::simulation_stop(&hook);
    assert!(common::hook_log(&hook).is_empty());
}

#[test]
fn a_multiplayer_client_is_not_told_to_reinstall() {
    let hook = hook_environment(&adapter());
    expect(hook.load("is_server = false").exec());
    // Missions run on the server only, so there was nothing to run here.
    common::simulation_stop(&hook);
    assert!(common::hook_log(&hook).is_empty());
}

#[test]
fn calls_outside_a_mission_are_errors() {
    let hook = hook_environment(&adapter());
    // Nothing to stop yet, which is fine.
    common::simulation_stop(&hook);
    for (call, expected) in [
        ("minerva.begin_sweep(0)", "no mission is running"),
        ("minerva.hook('nonsense')", "unknown hook event"),
        ("minerva.mission_start({})", "airbases"),
    ] {
        let code = format!(
            "local minerva = require('minerva_dcs')
            local ok, problem = pcall(function() {call} end)
            return ok, tostring(problem)"
        );
        let (ok, problem): (bool, String) = expect(hook.load(code).eval());
        assert!(!ok);
        assert!(problem.contains(expected), "{problem}");
    }
}

/// Measured over a scenario of its own rather than all tests, which run in
/// parallel and in several processes.
#[test]
fn most_lua_lines_run() {
    let lines = Rc::new(RefCell::new(BTreeSet::new()));
    let adapter = adapter();
    let scenario = format!(
        "{EMPTY_MAP}
        mock.add_group{{ name = 'Tanks', category = 2, count = 2 }}
        mock.add_group{{ name = 'Patrol', category = 2 }}"
    );
    let sim = Sim::prepare(&any_port(), &scenario);
    coverage::record(&sim.lua, "@minerva-mission.lua", &lines);
    sim.provide(&adapter);
    sim.load_scripts();
    sim.settle();
    sim.exec("mock.add_group{ name = 'Late', category = 0 } mock.add_static()");

    // Orders arrive over gRPC, from a thread of their own.
    let url = sim.url();
    let client = std::thread::spawn(move || common::send_stop(url, "Tanks"));
    while !client.is_finished() {
        sim.run(0.1);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    expect(client.join());

    // Something goes wrong while reading, and while carrying out an order.
    sim.exec("mock.group('Patrol').unreadable = true mock.group('Tanks').broken = true");
    sim.run_unchecked(5.0);
    let url = sim.url();
    let client = std::thread::spawn(move || common::send_stop(url, "Tanks"));
    while !client.is_finished() {
        sim.run_unchecked(0.1);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(client.join().is_err(), "the engine raised an error");
    let mission = coverage::report("minerva-mission.lua", MISSION, &lines);

    let hook_lines = Rc::new(RefCell::new(BTreeSet::new()));
    let hook = common::bare_hook_environment();
    coverage::record(&hook, "@minerva-hook.lua", &hook_lines);
    common::provide_module(&hook, &adapter);
    common::run_hook(&hook);
    common::simulation_stop(&hook);
    common::simulation_stop(&hook); // this time without a mission before it
    let hook = coverage::report("minerva-hook.lua", HOOK, &hook_lines);

    // What is left are failures to start, tested above.
    assert!(mission > 0.9, "{mission}");
    assert!(hook > 0.8, "{hook}");
}
