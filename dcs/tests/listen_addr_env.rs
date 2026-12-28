//! In a test binary of its own because it changes the environment of the process.

mod common;

use common::{EMPTY_MAP, Sim, adapter, saved_games};

#[test]
fn the_environment_overrides_the_configuration_file() {
    // SAFETY: this binary has one test, so no other thread uses the environment.
    unsafe { std::env::set_var("MINERVA_LISTEN_ADDR", "127.0.0.1:0") };
    let folder = saved_games(Some("listen_address = 'would not parse'"));
    let sim = Sim::new(&adapter(), &folder, EMPTY_MAP);
    sim.settle();
    assert!(sim.url().starts_with("http://127.0.0.1:"));
}
