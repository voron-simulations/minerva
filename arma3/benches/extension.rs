//! Measures the full `group:upsert` call path -- string marshalling,
//! `FromArma` parsing, and the `StateCache` write -- since that's what runs
//! for each group whose state changed (or is due its periodic refresh) in
//! `fnc_pushGroup.sqf` (one call for the whole group, its full unit list
//! included, not one per tracked unit).

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use minerva::init;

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
    let extension = init().testing();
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

/// The most waypoints the addon adds to a route (`MAX_ADDED` in `route.rs`),
/// which then travel with every push of the group.
const VIAS: usize = 100;

fn bench_group_upsert_split_route(c: &mut Criterion) {
    let extension = init().testing();
    let (_, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);

    let vias = (0..VIAS).map(|i| format!(r#"["VIA",[{}.5,20000.5,100.5]]"#, 10_000 + i * 100));
    let waypoints: Vec<String> = vias
        .chain([r#"["MOVE",[20000.5,20000.5,100.5]]"#.to_string()])
        .collect();
    let waypoints = format!("[{}]", waypoints.join(","));
    let units = units_arg();
    c.bench_function("group_upsert_split_route", |b| {
        b.iter(|| {
            let args = vec![
                quoted("g1"),
                quoted("WEST"),
                quoted("Alpha 1-1"),
                "false".to_string(),
                "[1,1,1]".to_string(),
                "false".to_string(),
                "1".to_string(),
                waypoints.clone(),
                units.clone(),
            ];
            black_box(extension.call("group:upsert", Some(args)));
        });
    });
}

fn bench_route_split(c: &mut Criterion) {
    let extension = init().testing();
    c.bench_function("route_split", |b| {
        b.iter(|| {
            let args = ["[0.5,0.5]", "[[30000.5,30000.5]]", "false"].map(str::to_string);
            black_box(extension.call("route:split", Some(args.to_vec())));
        });
    });
}

criterion_group!(
    benches,
    bench_group_upsert,
    bench_group_upsert_split_route,
    bench_route_split
);
criterion_main!(benches);
