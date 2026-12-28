//! What the adapter costs the simulation thread.

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use minerva_dcs_adapter::geo::world_bounds;
use minerva_dcs_adapter::mission::{Mission, Reading};
use minerva_dcs_adapter::model::{Category, GroupSnapshot, UnitSnapshot, Vec3};
use minerva_dcs_adapter::queue::{Order, OrderKind, OrderQueue};
use minerva_server::{CommandId, Dispatcher, StateCache};

#[path = "../tests/common/mod.rs"]
mod common;

use common::{EMPTY_MAP, Sim, adapter, any_port};

const GROUPS: usize = 500;
const UNITS_PER_GROUP: usize = 4;
/// What the adapter publishes at most in one tick.
const SLICE: usize = 64;

/// All groups change with every call, the worst case for the cache.
fn snapshots(step: u32) -> Vec<Reading> {
    (0..GROUPS)
        .map(|g| GroupSnapshot {
            name: format!("Group {g}").into_bytes(),
            coalition: 1,
            category: Category::Ground,
            units: (0..UNITS_PER_GROUP)
                .map(|u| UnitSnapshot {
                    name: format!("Group {g} unit {u}").as_str().into(),
                    type_name: "T-72B".to_string(),
                    position: Vec3 {
                        x: f64::from(step),
                        y: 0.0,
                        z: u as f64,
                    },
                    forward: Vec3 {
                        x: 1.0,
                        ..Vec3::default()
                    },
                    velocity: Vec3::default(),
                    life: 1.0,
                    full_life: 1.0,
                    fuel: 1.0,
                    is_player: false,
                    is_infantry: false,
                    in_air: false,
                })
                .collect(),
        })
        .map(Reading::Group)
        .collect()
}

/// The Rust part alone: mapping and caching 500 groups of 4 units.
fn sweep_publish(c: &mut Criterion) {
    let (queue, dispatcher) = orders();
    let cache = StateCache::new();
    let mut mission = Mission::new(0);
    let mut step = 0;
    let mut clock = 0.0;
    c.bench_function("sweep_publish_500_groups_2000_units", |b| {
        b.iter_batched(
            || {
                step += 1;
                snapshots(step)
            },
            |groups| {
                for slice in groups.chunks(SLICE) {
                    clock += 0.1;
                    mission.poll(&queue, &dispatcher, 0, clock, clock);
                    let published = mission.update(&cache, slice, slice.len(), 0.0);
                    assert!(black_box(published).is_ok());
                }
            },
            BatchSize::LargeInput,
        );
    });
}

/// The shipped script reading 500 groups of 4 units out of the mock and handing
/// them over. The mock's own cost is included and says nothing about DCS's.
fn sweep_through_lua(c: &mut Criterion) {
    let scenario = format!(
        r#"{EMPTY_MAP}
        for i = 1, {GROUPS} do
            mock.add_group{{ name = "Group " .. i, category = 2, count = {UNITS_PER_GROUP}, x = i }}
        end"#
    );
    let sim = Sim::new(&adapter(), &any_port(), &scenario);
    sim.settle();
    // How long a sweep takes depends on the time budget, so measure a stretch of
    // simulation time instead: ten ticks.
    c.bench_function("ten_ticks_500_groups_2000_units", |b| {
        b.iter(|| sim.run_unchecked(1.0));
    });
    // The frame that suffers most, over a sweep and its start.
    c.bench_function("longest_of_20_ticks_500_groups_2000_units", |b| {
        b.iter_custom(|iterations| {
            (0..iterations)
                .map(|_| {
                    let tick = || {
                        let started = Instant::now();
                        sim.run_unchecked(0.1);
                        started.elapsed()
                    };
                    (0..20).map(|_| tick()).max().unwrap_or_default()
                })
                .sum()
        });
    });
}

fn orders() -> (Arc<OrderQueue>, Dispatcher) {
    let timeout = Duration::from_secs(5);
    let queue = Arc::new(OrderQueue::new(timeout));
    let dispatcher = Dispatcher::new(queue.clone(), timeout);
    (queue, dispatcher)
}

fn order_poll(c: &mut Criterion) {
    let (queue, dispatcher) = orders();
    let cache = StateCache::new();
    let mut mission = Mission::new(0);
    mission
        .update(&cache, &snapshots(0)[..SLICE], SLICE, 0.0)
        .ok();

    c.bench_function("poll_empty", |b| {
        b.iter(|| black_box(mission.poll(&queue, &dispatcher, 8, 0.0, 0.0)));
    });
    c.bench_function("poll_8_orders", |b| {
        b.iter(|| {
            for i in 0..8 {
                let order = Order {
                    group: format!("Group {i}").into(),
                    kind: OrderKind::Stop,
                };
                queue.push(CommandId::from(i), order, Instant::now());
            }
            black_box(mission.poll(&queue, &dispatcher, 8, 0.0, 0.0))
        });
    });
}

fn bounds(c: &mut Criterion) {
    let points: Vec<[f64; 2]> = (0..2_100)
        .map(|i| [f64::from(i) * 100.0, f64::from(i) * -70.0])
        .collect();
    c.bench_function("world_bounds_2100_points", |b| {
        b.iter(|| world_bounds(black_box(&points).iter().copied()));
    });
}

criterion_group!(
    benches,
    sweep_publish,
    sweep_through_lua,
    order_poll,
    bounds
);
criterion_main!(benches);
