//! Where the adapter serves metrics, and that nothing about them stops a mission.

use std::sync::Arc;
use std::time::Duration;

use minerva_dcs_adapter::bridge::Adapter;

mod common;

use common::{ANY_PORT, EMPTY_MAP, Sim, adapter, any_port, free_addr, saved_games, scrape};

const TIMEOUT: Duration = Duration::from_secs(5);

fn listening_and(config: &str) -> std::path::PathBuf {
    saved_games(Some(&format!("listen_address = '127.0.0.1:0'\n{config}")))
}

#[test]
fn metrics_are_served_without_any_configuration() {
    let default = free_addr();
    let adapter = Arc::new(Adapter::new(TIMEOUT, default));
    let scenario = format!(
        r#"{EMPTY_MAP}
        mock.add_group{{ name = "Tanks", category = 2, count = 3 }}"#
    );
    let sim = Sim::new(&adapter, &any_port(), &scenario);
    sim.settle();
    let text = scrape(default);
    assert!(
        text.contains(r#"minerva_build_info{adapter="dcs","#),
        "{text}"
    );
    let tanks = |line: &str| line.starts_with("minerva_units{") && line.ends_with(" 3");
    assert!(text.lines().any(tanks), "{text}");
}

#[test]
fn the_configuration_file_can_move_them() {
    let addr = free_addr();
    let folder = listening_and(&format!("metrics_address = '{addr}'"));
    let sim = Sim::new(&adapter(), &folder, EMPTY_MAP);
    sim.settle();
    assert!(scrape(addr).starts_with("HTTP/1.1 200 "));
}

#[test]
fn a_bad_address_is_logged_once_and_leaves_the_default() {
    for (config, named) in [("'nonsense'", "nonsense"), ("{}", "table")] {
        let default = free_addr();
        let adapter = Arc::new(Adapter::new(TIMEOUT, default));
        let folder = listening_and(&format!("metrics_address = {config}"));
        let sim = Sim::new(&adapter, &folder, EMPTY_MAP);
        sim.run_unchecked(5.0);
        let errors = sim.errors();
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert!(errors[0].contains(named) && errors[0].contains(&default.to_string()));
        assert!(scrape(default).starts_with("HTTP/1.1 200 "));

        // The server goes on, so there is nothing new to say.
        let next = Sim::new(&adapter, &folder, EMPTY_MAP);
        next.settle();
    }
}

#[test]
fn a_taken_port_is_logged_and_the_mission_runs_without_metrics() {
    let taken = common::expect(std::net::TcpListener::bind(ANY_PORT));
    let addr = common::expect(taken.local_addr());
    let sim = Sim::new(
        &Arc::new(Adapter::new(TIMEOUT, addr)),
        &any_port(),
        EMPTY_MAP,
    );
    sim.run_unchecked(5.0);
    let errors = sim.errors();
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert!(errors[0].contains(&addr.to_string()), "{errors:?}");
    assert!(sim.url().starts_with("http://127.0.0.1:"));
}
