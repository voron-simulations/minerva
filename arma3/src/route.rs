//! Where to put the extra waypoints that break up a route's long legs. Only the
//! geometry: which groups get them, and which of them would end up on the wrong
//! side of a shoreline, needs the game, see `fnc_addRoute.sqf`.

/// A point in the map plane. The points between two stops go on the surface,
/// whose height only the game knows.
pub type Point = (f64, f64);

/// Longest leg given to the engine in one piece. Vehicle groups were seen not to
/// set off at all on some orders, and long legs are the suspect.
const MAX_LEG_METERS: f64 = 500.0;

/// Most points added to one route. They are engine waypoints that the addon
/// reads and sends with every state push of the group, and the answer to SQF
/// has to fit in Arma's 10 kB buffer.
const MAX_ADDED: usize = 100;

/// The points to add on each leg of a route, in travel order: one entry for the
/// way from `start` to the first stop, one per further stop and, if the route
/// repeats, one for the way back from the last stop to the first. A leg that is
/// short enough has an empty entry.
///
/// Each leg is cut into equal parts of at most [`MAX_LEG_METERS`], or longer
/// ones on a route so long that it could take more than [`MAX_ADDED`] points: an
/// order must not fail for being long.
pub fn split_route(start: Point, stops: &[Point], repeats: bool) -> Vec<Vec<Point>> {
    let way_back = stops.first().filter(|_| repeats);
    let legs: Vec<(Point, Point)> = std::iter::once(&start)
        .chain(stops)
        .copied()
        .zip(stops.iter().chain(way_back).copied())
        .collect();

    let total: f64 = legs.iter().map(|&(from, to)| distance(from, to)).sum();
    // A leg gets fewer than length / longest points, so with this lower bound
    // all of them together stay below MAX_ADDED.
    let longest = MAX_LEG_METERS.max(total / MAX_ADDED as f64);
    legs.into_iter()
        .map(|(from, to)| split_leg(from, to, longest))
        .collect()
}

fn split_leg(from: Point, to: Point, longest: f64) -> Vec<Point> {
    // The cast turns the NaN of a length that overflowed into 0, i.e. no split.
    let parts = (distance(from, to) / longest).ceil() as usize;
    (1..parts)
        .map(|part| {
            let share = part as f64 / parts as f64;
            (
                round_to_decimeter(from.0 + (to.0 - from.0) * share),
                round_to_decimeter(from.1 + (to.1 - from.1) * share),
            )
        })
        .collect()
}

fn distance(from: Point, to: Point) -> f64 {
    (to.0 - from.0).hypot(to.1 - from.1)
}

/// SQF keeps no more than this at map coordinates, and it keeps the answer short.
fn round_to_decimeter(meters: f64) -> f64 {
    (meters * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: Point = (1000.0, 1000.0);

    fn east(meters: f64) -> Point {
        (START.0 + meters, START.1)
    }

    /// The legs a group ends up travelling between two stops.
    fn sub_leg_lengths(from: Point, vias: &[Point], to: Point) -> Vec<f64> {
        let points: Vec<Point> = [from]
            .into_iter()
            .chain(vias.to_vec())
            .chain([to])
            .collect();
        points
            .windows(2)
            .map(|pair| distance(pair[0], pair[1]))
            .collect()
    }

    #[test]
    fn a_leg_up_to_the_maximum_is_not_split() {
        for meters in [0.0, 1.0, 499.9, 500.0] {
            assert_eq!(
                split_route(START, &[east(meters)], false),
                vec![vec![]],
                "{meters}"
            );
        }
    }

    #[test]
    fn a_longer_leg_is_split_into_equal_parts() {
        assert_eq!(
            split_route(START, &[east(501.0)], false),
            vec![vec![east(250.5)]]
        );
        assert_eq!(
            split_route(START, &[east(1000.0)], false),
            vec![vec![east(500.0)]]
        );
        assert_eq!(
            split_route(START, &[east(1200.0)], false),
            vec![vec![east(400.0), east(800.0)]]
        );
    }

    #[test]
    fn a_diagonal_leg_is_measured_and_split_along_its_line() {
        // 600 by 800 is 1000 m.
        assert_eq!(
            split_route((0.0, 0.0), &[(-600.0, 800.0)], false),
            vec![vec![(-300.0, 400.0)]]
        );
    }

    #[test]
    fn every_leg_of_a_route_is_split_on_its_own() {
        let stops = [east(600.0), east(700.0), east(1700.0)];
        assert_eq!(
            split_route(START, &stops, false),
            vec![vec![east(300.0)], vec![], vec![east(1200.0)]]
        );
    }

    #[test]
    fn a_route_that_repeats_has_a_leg_back_to_its_first_stop() {
        let stops = [east(100.0), east(1100.0)];
        assert_eq!(
            split_route(START, &stops, true),
            // Back to the first stop, not to where the group started.
            vec![vec![], vec![east(600.0)], vec![east(600.0)]]
        );
        assert_eq!(
            split_route(START, &[east(100.0)], true),
            vec![vec![], vec![]]
        );
    }

    #[test]
    fn no_stops_mean_no_legs() {
        assert!(split_route(START, &[], false).is_empty());
        assert!(split_route(START, &[], true).is_empty());
    }

    #[test]
    fn a_route_across_a_big_map_keeps_to_the_maximum() {
        // Corner to corner of a 30 km map.
        let end = (30_000.0, 30_000.0);
        let legs = split_route((0.0, 0.0), &[end], false);
        assert_eq!(legs[0].len(), 84);
        for length in sub_leg_lengths((0.0, 0.0), &legs[0], end) {
            assert!(length <= MAX_LEG_METERS + 0.2, "{length}");
        }
    }

    #[test]
    fn parts_get_longer_once_a_route_would_need_too_many() {
        for (stop_count, side) in [(1, 60_000.0), (8, 30_000.0), (150, 30_000.0), (2000, 700.0)] {
            let stops: Vec<Point> = (0..stop_count)
                .map(|i| if i % 2 == 0 { (side, 0.0) } else { (0.0, 0.0) })
                .collect();
            for repeats in [false, true] {
                let legs = split_route((0.0, 0.0), &stops, repeats);
                assert_eq!(legs.len(), stop_count + usize::from(repeats));
                let added: usize = legs.iter().map(Vec::len).sum();
                assert!(added <= MAX_ADDED, "{stop_count} stops: {added}");
            }
        }
        // It still splits as far as it may instead of giving up.
        assert_eq!(
            split_route((0.0, 0.0), &[(60_000.0, 0.0)], false)[0].len(),
            MAX_ADDED - 1
        );
    }

    #[test]
    fn coordinates_too_large_to_measure_are_left_alone() {
        // The server only refuses NaN and infinity, so a length can overflow.
        let far = (f64::MAX, f64::MAX);
        assert_eq!(
            split_route((-f64::MAX, 0.0), &[far, START], false),
            vec![vec![], vec![]]
        );
    }

    #[test]
    fn points_are_rounded_to_what_the_game_can_place() {
        assert_eq!(
            split_route((0.0, 0.0), &[(1100.0, 0.0)], false),
            vec![vec![(366.7, 0.0), (733.3, 0.0)]]
        );
    }
}
