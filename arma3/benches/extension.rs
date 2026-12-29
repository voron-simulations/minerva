//! Measures the full `group:upsert` call path -- string marshalling,
//! `FromArma` parsing, and the `StateCache` write -- since that's what runs
//! for each group whose state changed (or is due its periodic refresh) in
//! `fnc_pushGroup.sqf` (one call for the whole group, its full unit list
//! included, not one per tracked unit).

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};

/// Not the default port, which may be in use.
fn extension() -> arma_rs::Extension {
    minerva::extension(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
}

fn quoted(s: &str) -> String {
    format!("\"{s}\"")
}

/// A 12-man squad plus its vehicle: representative of the largest single
/// `group:upsert` call a real mission produces (see docs/in-game-testing.md's
/// large-group check).
const UNITS_PER_GROUP: usize = 13;

fn unit_literal(i: usize) -> String {
    format!(
        "[{},{},{},[{},{},{}],45,[1,2,3],0.1]",
        quoted(&format!("u{i}")),
        quoted("INFANTRY"),
        quoted("B_Soldier_F"),
        100.0 + i as f64,
        200.0,
        300.0,
    )
}

fn units_arg() -> String {
    format!(
        "[{}]",
        (0..UNITS_PER_GROUP)
            .map(unit_literal)
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn bench_group_upsert(c: &mut Criterion) {
    let extension = extension().testing();
    let (_, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);

    let units = units_arg();
    c.bench_function("group_upsert", |b| {
        b.iter(|| {
            let args = vec![
                quoted("g1"),
                quoted("WEST"),
                quoted("Alpha 1-1"),
                "false".to_string(),
                "[1,1,1]".to_string(),
                "false".to_string(),
                "1".to_string(),
                "[]".to_string(),
                units.clone(),
            ];
            black_box(extension.call("group:upsert", Some(args)));
        });
    });
}

/// What `fnc_updateRouteWatches.sqf` calls once per `ORDERS_INTERVAL` for each
/// group on a route: here one with three vehicles behind its leader's, and a
/// company-sized one.
fn bench_followers_step(c: &mut Criterion) {
    let extension = extension().testing();
    let follower =
        r#"[[12345.6,12345.6],["watching",[12345.6,12345.6],30.1,[[12345.6,12345.6],90.1,2]]]"#;
    for count in [3, 20] {
        let followers = format!("[{}]", vec![follower; count].join(","));
        c.bench_function(&format!("followers_step/{count}"), |b| {
            b.iter(|| {
                let args = vec![
                    "5.01".to_string(),
                    "false".to_string(),
                    "[13000.1,12345.6]".to_string(),
                    followers.clone(),
                ];
                black_box(extension.call("followers:step", Some(args)));
            });
        });
    }
}

criterion_group!(benches, bench_group_upsert, bench_followers_step);
criterion_main!(benches);
