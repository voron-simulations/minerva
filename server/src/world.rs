//! What an adapter reports about the simulation it runs, as opposed to the wire
//! form clients read ([`proto::SimulationInfo`]).

use std::fmt;

use crate::geo::TransverseMercator;
use crate::proto;

/// Why a world description was refused. An error for the adapter to handle
/// rather than a value the server drops and logs: a plugin may have no log the
/// server's messages reach (the Arma extension installs no `tracing`
/// subscriber), and a client would only see a world without a size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidWorld(String);

impl InvalidWorld {
    pub(crate) fn new(reason: String) -> Self {
        Self(reason)
    }
}

impl fmt::Display for InvalidWorld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidWorld {}

/// Horizontal extent of the world, the domain counterpart of
/// [`proto::WorldBounds`]. Finite, and `min < max` on both axes.
///
/// The only way to describe the extent, whether an engine knows a size or
/// bounds, so that the `world_size` and `world_bounds` clients see, which are
/// both derived from it, cannot contradict each other.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldBounds {
    min: [f64; 2],
    max: [f64; 2],
}

impl WorldBounds {
    /// For an engine that knows the world's corners, as `[x, y]` in meters.
    pub fn from_corners(min: [f64; 2], max: [f64; 2]) -> Result<Self, InvalidWorld> {
        // The extent also has to be finite, which two huge finite corners do
        // not ensure. A finite, positive extent rules out bad corners as well.
        let is_valid = |axis: usize| {
            let extent = max[axis] - min[axis];
            extent.is_finite() && extent > 0.0
        };
        if is_valid(0) && is_valid(1) {
            Ok(Self { min, max })
        } else {
            Err(InvalidWorld::new(format!(
                "invalid world bounds: min {min:?}, max {max:?}"
            )))
        }
    }

    /// For an engine whose world has its origin at the south-west corner and
    /// that only knows how far it extends from there.
    pub fn from_size(size: [f64; 2]) -> Result<Self, InvalidWorld> {
        Self::from_corners([0.0, 0.0], size)
    }
}

impl From<WorldBounds> for proto::WorldBounds {
    fn from(bounds: WorldBounds) -> Self {
        proto::WorldBounds {
            min_x_meters: bounds.min[0],
            min_y_meters: bounds.min[1],
            max_x_meters: bounds.max[0],
            max_y_meters: bounds.max[1],
        }
    }
}

impl From<WorldBounds> for proto::WorldSize {
    fn from(bounds: WorldBounds) -> Self {
        proto::WorldSize {
            x_meters: bounds.max[0] - bounds.min[0],
            y_meters: bounds.max[1] - bounds.min[1],
        }
    }
}

/// What an adapter hands to [`crate::StateCache::set_simulation_info`].
///
/// Has no list of supported commands: `GetSimulationInfo` reports the
/// [`crate::Dispatcher`]'s, which is the one it enforces.
#[derive(Debug, Clone, PartialEq)]
pub struct SimulationInfo {
    /// Lowercase, stable identifier of the engine, see
    /// [`proto::SimulationInfo::engine`].
    pub engine: String,
    pub world_name: String,
    pub world_bounds: WorldBounds,
    /// How the world's planar meters map to latitude and longitude, if they do.
    pub geo_reference: Option<TransverseMercator>,
    pub factions: Vec<proto::Faction>,
    /// In-simulation and wall-clock time at the start, Unix seconds.
    pub start_sim_time: i64,
    pub start_real_time: i64,
}

impl From<SimulationInfo> for proto::SimulationInfo {
    fn from(info: SimulationInfo) -> Self {
        proto::SimulationInfo {
            world_name: info.world_name,
            world_size: Some(info.world_bounds.into()),
            factions: info.factions,
            engine: info.engine,
            supported_commands: Vec::new(),
            world_bounds: Some(info.world_bounds.into()),
            geo_reference: info.geo_reference.map(Into::into),
            simulation_start_sim_time: info.start_sim_time,
            simulation_start_real_time: info.start_real_time,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(bounds: Result<WorldBounds, InvalidWorld>) -> (proto::WorldSize, proto::WorldBounds) {
        match bounds {
            Ok(bounds) => (bounds.into(), bounds.into()),
            Err(err) => panic!("{err}"),
        }
    }

    #[test]
    fn corners_determine_the_size() {
        let (size, bounds) = wire(WorldBounds::from_corners(
            [-600_000.0, -560_000.0],
            [400_000.0, -160_000.0],
        ));
        assert_eq!((size.x_meters, size.y_meters), (1_000_000.0, 400_000.0));
        assert_eq!(
            (bounds.min_x_meters, bounds.min_y_meters),
            (-600_000.0, -560_000.0)
        );
        assert_eq!(
            (bounds.max_x_meters, bounds.max_y_meters),
            (400_000.0, -160_000.0)
        );
    }

    #[test]
    fn a_size_starts_at_the_origin() {
        let (size, bounds) = wire(WorldBounds::from_size([15_360.0, 10_240.0]));
        assert_eq!((size.x_meters, size.y_meters), (15_360.0, 10_240.0));
        assert_eq!((bounds.min_x_meters, bounds.min_y_meters), (0.0, 0.0));
        assert_eq!(
            (bounds.max_x_meters, bounds.max_y_meters),
            (15_360.0, 10_240.0)
        );
    }

    #[test]
    fn rejects_bounds_that_enclose_nothing_finite() {
        for (min, max) in [
            ([1.0, 0.0], [0.0, 1.0]),
            ([0.0, 1.0], [1.0, 0.0]),
            ([0.0, 0.0], [0.0, 1.0]),
            ([f64::NAN, 0.0], [1.0, 1.0]),
            ([0.0, 0.0], [1.0, f64::NAN]),
            ([0.0, f64::NEG_INFINITY], [1.0, 1.0]),
            ([0.0, 0.0], [f64::INFINITY, 1.0]),
            // Finite corners, infinite extent.
            ([-f64::MAX, 0.0], [f64::MAX, 1.0]),
        ] {
            match WorldBounds::from_corners(min, max) {
                Ok(bounds) => panic!("accepted {bounds:?}"),
                Err(err) => assert!(err.to_string().starts_with("invalid world bounds")),
            }
        }
        assert!(WorldBounds::from_size([0.0, 1.0]).is_err());
    }
}
