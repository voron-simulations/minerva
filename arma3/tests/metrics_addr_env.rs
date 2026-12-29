//! `MINERVA_METRICS_ADDR` is read from the process environment, so this is a
//! separate binary with a single test, for the reason given in
//! `listen_addr_env.rs`.

use std::ffi::OsStr;
use std::net::{SocketAddr, TcpListener, TcpStream};

use arma_rs::testing::Extension;

const ENV: &str = "MINERVA_METRICS_ADDR";

/// What `metrics` returns after a `start`, which has to work whatever the variable
/// is, and whether the default address then accepts connections.
fn metrics_with_env(env: Option<&OsStr>, default: SocketAddr) -> (String, i32, bool) {
    // SAFETY: this is the only test in the binary, and the server of an earlier
    // call has been stopped and joined, so no other thread reads or writes the
    // environment while we change it.
    unsafe {
        match env {
            Some(value) => std::env::set_var(ENV, value),
            None => std::env::remove_var(ENV),
        }
    }
    let extension: Extension = minerva::extension(default).testing();
    let (result, code) = extension.call("start", Some(vec!["\"127.0.0.1:0\"".to_string()]));
    assert_eq!(
        code, 0,
        "{env:?} must not keep the server from starting: {result}"
    );
    let (metrics, code) = extension.call("metrics", None);
    let is_default_served = TcpStream::connect(default).is_ok();
    assert_eq!(extension.call("stop", None).1, 0);
    (metrics, code, is_default_served)
}

/// Stands in for the real default, which may be in use on this machine. Not on
/// 127.0.0.1, where the servers ask for any port and could be given this one.
fn free_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.1.1:0").and_then(|listener| listener.local_addr());
    match listener {
        Ok(addr) => addr,
        Err(err) => panic!("no free port: {err}"),
    }
}

#[test]
fn metrics_are_served_where_the_environment_says() {
    let default = free_addr();
    for unset in [None, Some("")] {
        let served = metrics_with_env(unset.map(OsStr::new), default);
        assert_eq!(served, (default.to_string(), 0, true), "{unset:?}");
    }

    let (addr, code, is_default_served) =
        metrics_with_env(Some(OsStr::new("127.0.0.1:0")), default);
    assert_eq!(code, 0, "{addr}");
    assert!(
        addr.starts_with("127.0.0.1:") && addr != default.to_string(),
        "{addr}"
    );
    assert!(!is_default_served);

    // An error, so that it is logged, but served all the same.
    let mut bad: Vec<(&OsStr, &str)> = vec![(OsStr::new("off"), "off")];
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        bad.push((OsStr::from_bytes(b"\xff"), "not valid UTF-8"));
    }
    for (value, reason) in bad {
        let (error, code, is_default_served) = metrics_with_env(Some(value), default);
        assert_ne!(code, 0, "{value:?}");
        assert!(
            error.contains(reason) && error.contains(&default.to_string()),
            "{error}"
        );
        assert!(is_default_served, "{value:?}");
    }
}
