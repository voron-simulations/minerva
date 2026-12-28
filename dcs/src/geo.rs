//! The extent of the world. DCS does not tell scripts how large a map is, so it
//! is derived from what stands on it.

use minerva_server::WorldBounds;

/// Added on every side, so that the bounds hold where units go and not only
/// where they start.
const MARGIN: f64 = 100_000.0;

/// Bounds are rounded outwards to a multiple of this.
const STEP: f64 = 10_000.0;

/// The box around `points`, given as `[east, north]`, with room to spare.
pub fn world_bounds(points: impl IntoIterator<Item = [f64; 2]>) -> Result<WorldBounds, String> {
    let [min, max] = points
        .into_iter()
        .filter(|point| point.iter().all(|c| c.is_finite()))
        .fold(
            [[f64::INFINITY; 2], [f64::NEG_INFINITY; 2]],
            |[min, max], [east, north]| {
                [
                    [min[0].min(east), min[1].min(north)],
                    [max[0].max(east), max[1].max(north)],
                ]
            },
        );
    if min[0] > max[0] {
        return Err("no airbase or unit to derive the world bounds from".to_string());
    }
    WorldBounds::from_corners(
        min.map(|c| ((c - MARGIN) / STEP).floor() * STEP),
        max.map(|c| ((c + MARGIN) / STEP).ceil() * STEP),
    )
    .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use minerva_server::proto;

    use super::*;

    fn corners(points: &[[f64; 2]]) -> [f64; 4] {
        match world_bounds(points.iter().copied()) {
            Ok(bounds) => {
                let b = proto::WorldBounds::from(bounds);
                [
                    b.min_x_meters,
                    b.min_y_meters,
                    b.max_x_meters,
                    b.max_y_meters,
                ]
            }
            Err(err) => panic!("{err}"),
        }
    }

    #[test]
    fn adds_the_margin_and_rounds_outwards() {
        assert_eq!(
            corners(&[[-281_713.4, 5_000.0], [647_369.0, -12_345.6]]),
            [-390_000.0, -120_000.0, 750_000.0, 110_000.0]
        );
    }

    #[test]
    fn one_point_is_enough() {
        assert_eq!(
            corners(&[[0.0, 0.0]]),
            [-100_000.0, -100_000.0, 100_000.0, 100_000.0]
        );
    }

    #[test]
    fn skips_positions_that_are_not_numbers() {
        assert_eq!(
            corners(&[[f64::NAN, 0.0], [0.0, 0.0], [0.0, f64::INFINITY]]),
            corners(&[[0.0, 0.0]])
        );
    }

    #[test]
    fn nothing_to_enclose_is_an_error() {
        assert!(world_bounds([]).is_err());
        assert!(world_bounds([[f64::NAN, 1.0]]).is_err());
    }
}
