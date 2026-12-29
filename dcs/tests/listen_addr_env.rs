//! In a test binary of its own because it changes the environment of the process.

mod common;

use common::{EMPTY_MAP, Sim, adapter, free_addr, saved_games, scrape};

#[test]
fn the_environment_overrides_the_configuration_file() {
    let metrics_addr = free_addr();
    // SAFETY: this binary has one test, so no other thread uses the environment.
    unsafe {
        std::env::set_var("MINERVA_LISTEN_ADDR", "127.0.0.1:0");
        std::env::set_var("MINERVA_METRICS_ADDR", metrics_addr.to_string());
    }
    let folder = saved_games(Some(
        "listen_address = 'would not parse'; metrics_address = 'nor would this'",
    ));
    let sim = Sim::new(&adapter(), &folder, EMPTY_MAP);
    sim.settle();
    assert!(sim.url().starts_with("http://127.0.0.1:"));
    assert!(scrape(metrics_addr).starts_with("HTTP/1.1 200 "));
}
