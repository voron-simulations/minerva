//! An adapter whose engine works in latitude and longitude projects every unit
//! it pushes, on the engine's own thread, so one mission's worth of positions
//! must cost next to nothing in a frame. Measured per 1000 points.

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use minerva_server::geo::{GridPoint, LatLon, TransverseMercator};

const POINTS: u32 = 1_000;

fn bench_transverse_mercator(c: &mut Criterion) {
    let projection =
        TransverseMercator::new(33.0, 0.9996, -99_517.0, -4_998_115.0).expect("valid projection");
    let geographic: Vec<LatLon> = (0..POINTS)
        .map(|i| f64::from(i) / f64::from(POINTS))
        .map(|t| LatLon {
            latitude: 40.0 + 5.0 * t,
            longitude: 27.0 + 20.0 * t,
        })
        .collect();
    let grid: Vec<GridPoint> = geographic.iter().map(|p| projection.to_grid(*p)).collect();

    let mut group = c.benchmark_group("transverse_mercator");
    group.throughput(Throughput::Elements(POINTS.into()));
    group.bench_function("to_grid", |b| {
        b.iter(|| {
            for point in &geographic {
                black_box(projection.to_grid(black_box(*point)));
            }
        });
    });
    group.bench_function("to_lat_lon", |b| {
        b.iter(|| {
            for point in &grid {
                black_box(projection.to_lat_lon(black_box(*point)));
            }
        });
    });
    group.finish();
}

criterion_group!(benches, bench_transverse_mercator);
criterion_main!(benches);
