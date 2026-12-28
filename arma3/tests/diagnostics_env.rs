//! `MINERVA_DIAGNOSTICS` is read from the process environment, so this is a
//! separate binary with a single test, for the reason given in
//! `listen_addr_env.rs`.

use std::ffi::OsStr;

use arma_rs::testing::Extension;
use minerva::init;

const ENV: &str = "MINERVA_DIAGNOSTICS";

/// What the addon gets from `diagnostics` with the variable set to `env`. The
/// server is not started: the addon may ask whether or not `start` worked.
fn diagnostics_with_env(env: Option<&OsStr>) -> (String, i32) {
    // SAFETY: this is the only test in the binary and it starts no server, so
    // no other thread reads or writes the environment while we change it.
    unsafe {
        match env {
            Some(value) => std::env::set_var(ENV, value),
            None => std::env::remove_var(ENV),
        }
    }
    let extension: Extension = init().testing();
    extension.call("diagnostics", None)
}

#[test]
fn diagnostics_follow_the_environment() {
    // XEH_postInit.sqf compares the result with the text "true".
    for (env, expected) in [
        (None, "false"),
        (Some(""), "false"),
        (Some("0"), "false"),
        (Some("1"), "true"),
    ] {
        assert_eq!(
            diagnostics_with_env(env.map(OsStr::new)),
            (expected.to_string(), 0),
            "{env:?}"
        );
    }

    let (error, code) = diagnostics_with_env(Some(OsStr::new("yes")));
    assert_ne!(code, 0, "a typo must be reported, not taken as off");
    assert!(error.contains(ENV) && error.contains("yes"), "{error}");

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let (error, code) = diagnostics_with_env(Some(OsStr::from_bytes(b"\xff")));
        assert_ne!(code, 0);
        assert!(error.contains("not valid UTF-8"), "{error}");
    }
}
