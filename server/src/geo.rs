//! Transverse Mercator between WGS 84 latitude/longitude and planar meters, for
//! adapters whose engine works in one of the two and for checking other
//! implementations against (see `tests/fixtures/transverse_mercator.csv`).
//!
//! Krüger's series to sixth order in the third flattening, as given by Karney,
//! "Transverse Mercator with an accuracy of a few nanometers" (2011),
//! <https://arxiv.org/abs/1002.1417>. Within 30 degrees of the central meridian
//! both directions agree with the exact projection to better than a micrometer.
//! Farther out the error grows, and beyond 90 degrees the result has no meaning.

use crate::proto;
use crate::world::InvalidWorld;

/// WGS 84 semi-major axis in meters and flattening.
const SEMI_MAJOR_AXIS: f64 = 6_378_137.0;
const FLATTENING: f64 = 1.0 / 298.257_223_563;
/// Eccentricity squared.
const E2: f64 = FLATTENING * (2.0 - FLATTENING);
/// Third flattening, the variable the series are expanded in.
const N: f64 = FLATTENING / (2.0 - FLATTENING);
/// Radius of the sphere with the same meridian length as the ellipsoid.
const RECTIFYING_RADIUS: f64 = SEMI_MAJOR_AXIS / (1.0 + N)
    * (1.0 + N * N * (1.0 / 4.0 + N * N * (1.0 / 64.0 + N * N / 256.0)));

/// `coefficients[0] * n^first_power + coefficients[1] * n^(first_power + 1) + ...`
const fn series_in_n(first_power: usize, coefficients: &[f64]) -> f64 {
    let mut sum = 0.0;
    let mut i = coefficients.len();
    while i > 0 {
        i -= 1;
        sum = sum * N + coefficients[i];
    }
    let mut power = 0;
    while power < first_power {
        sum *= N;
        power += 1;
    }
    sum
}

/// Karney's alpha: from the conformal sphere to the ellipsoid (his eq. 35).
#[rustfmt::skip]
const ALPHA: [f64; 6] = [
    series_in_n(1, &[1.0 / 2.0, -2.0 / 3.0, 5.0 / 16.0, 41.0 / 180.0, -127.0 / 288.0, 7_891.0 / 37_800.0]),
    series_in_n(2, &[13.0 / 48.0, -3.0 / 5.0, 557.0 / 1_440.0, 281.0 / 630.0, -1_983_433.0 / 1_935_360.0]),
    series_in_n(3, &[61.0 / 240.0, -103.0 / 140.0, 15_061.0 / 26_880.0, 167_603.0 / 181_440.0]),
    series_in_n(4, &[49_561.0 / 161_280.0, -179.0 / 168.0, 6_601_661.0 / 7_257_600.0]),
    series_in_n(5, &[34_729.0 / 80_640.0, -3_418_889.0 / 1_995_840.0]),
    series_in_n(6, &[212_378_941.0 / 319_334_400.0]),
];

/// Karney's beta: from the ellipsoid back to the conformal sphere (his eq. 36).
#[rustfmt::skip]
const BETA: [f64; 6] = [
    series_in_n(1, &[1.0 / 2.0, -2.0 / 3.0, 37.0 / 96.0, -1.0 / 360.0, -81.0 / 512.0, 96_199.0 / 604_800.0]),
    series_in_n(2, &[1.0 / 48.0, 1.0 / 15.0, -437.0 / 1_440.0, 46.0 / 105.0, -1_118_711.0 / 3_870_720.0]),
    series_in_n(3, &[17.0 / 480.0, -37.0 / 840.0, -209.0 / 4_480.0, 5_569.0 / 90_720.0]),
    series_in_n(4, &[4_397.0 / 161_280.0, -11.0 / 504.0, -830_251.0 / 7_257_600.0]),
    series_in_n(5, &[4_583.0 / 161_280.0, -108_847.0 / 3_991_680.0]),
    series_in_n(6, &[20_648_693.0 / 638_668_800.0]),
];

/// WGS 84 latitude and longitude in degrees, north and east positive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LatLon {
    pub latitude: f64,
    pub longitude: f64,
}

/// A point in planar meters, on the axes of [`proto::Position`]: `x` to grid
/// east, `y` to grid north.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridPoint {
    pub x: f64,
    pub y: f64,
}

/// A transverse Mercator projection on WGS 84 with latitude of origin 0, the
/// domain counterpart of [`proto::TransverseMercator`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransverseMercator {
    central_meridian: f64,
    scale_factor: f64,
    false_easting: f64,
    false_northing: f64,
}

impl TransverseMercator {
    /// Fails unless every parameter is finite, the central meridian (degrees) is
    /// a longitude in [-180, 180] and the scale factor is positive.
    pub fn new(
        central_meridian_degrees: f64,
        scale_factor: f64,
        false_easting_meters: f64,
        false_northing_meters: f64,
    ) -> Result<Self, InvalidWorld> {
        let valid = (-180.0..=180.0).contains(&central_meridian_degrees)
            && scale_factor.is_finite()
            && scale_factor > 0.0
            && false_easting_meters.is_finite()
            && false_northing_meters.is_finite();
        if !valid {
            return Err(InvalidWorld::new(format!(
                "invalid transverse Mercator: central meridian {central_meridian_degrees}, \
                 scale {scale_factor}, false origin ({false_easting_meters}, {false_northing_meters})"
            )));
        }
        Ok(Self {
            central_meridian: central_meridian_degrees,
            scale_factor,
            false_easting: false_easting_meters,
            false_northing: false_northing_meters,
        })
    }

    pub fn to_grid(&self, point: LatLon) -> GridPoint {
        let tau = point.latitude.to_radians().tan();
        let lambda = wrap_degrees(point.longitude - self.central_meridian).to_radians();

        let tau_conformal = conformal_tan(tau);
        let xi = tau_conformal.atan2(lambda.cos());
        let eta = (lambda.sin() / tau_conformal.hypot(lambda.cos())).asinh();
        let (d_xi, d_eta) = series(&ALPHA, xi, eta);

        let radius = self.scale_factor * RECTIFYING_RADIUS;
        GridPoint {
            x: self.false_easting + radius * (eta + d_eta),
            y: self.false_northing + radius * (xi + d_xi),
        }
    }

    /// The longitude is in [-180, 180).
    pub fn to_lat_lon(&self, point: GridPoint) -> LatLon {
        let radius = self.scale_factor * RECTIFYING_RADIUS;
        let xi = (point.y - self.false_northing) / radius;
        let eta = (point.x - self.false_easting) / radius;

        let (d_xi, d_eta) = series(&BETA, xi, eta);
        let (xi, eta) = (xi - d_xi, eta - d_eta);
        let tau_conformal = xi.sin() / eta.sinh().hypot(xi.cos());
        let lambda = eta.sinh().atan2(xi.cos());

        LatLon {
            latitude: geodetic_tan(tau_conformal).atan().to_degrees(),
            longitude: wrap_degrees(self.central_meridian + lambda.to_degrees()),
        }
    }
}

impl From<TransverseMercator> for proto::GeoReference {
    fn from(projection: TransverseMercator) -> Self {
        proto::GeoReference {
            projection: Some(proto::geo_reference::Projection::TransverseMercator(
                proto::TransverseMercator {
                    central_meridian_degrees: projection.central_meridian,
                    scale_factor: projection.scale_factor,
                    false_easting_meters: projection.false_easting,
                    false_northing_meters: projection.false_northing,
                },
            )),
        }
    }
}

/// The same angle in [-180, 180), so that a projection near the antimeridian
/// sees a small offset from its central meridian on both sides of it.
fn wrap_degrees(degrees: f64) -> f64 {
    // Untouched when already in range: the arithmetic below would cost it a
    // few of its last bits.
    if (-180.0..180.0).contains(&degrees) {
        return degrees;
    }
    (degrees + 180.0).rem_euclid(360.0) - 180.0
}

/// The sums over j of `c[j] sin(2j xi) cosh(2j eta)` and `c[j] cos(2j xi) sinh(2j eta)`.
fn series(coefficients: &[f64; 6], xi: f64, eta: f64) -> (f64, f64) {
    (1..).map(|j| 2.0 * f64::from(j)).zip(coefficients).fold(
        (0.0, 0.0),
        |(d_xi, d_eta), (j2, c)| {
            (
                d_xi + c * (j2 * xi).sin() * (j2 * eta).cosh(),
                d_eta + c * (j2 * xi).cos() * (j2 * eta).sinh(),
            )
        },
    )
}

/// Tangent of the conformal latitude from that of the geodetic one (eq. 7-9).
fn conformal_tan(tau: f64) -> f64 {
    let e = E2.sqrt();
    let secant = tau.hypot(1.0);
    let sigma = (e * (e * tau / secant).atanh()).sinh();
    tau * sigma.hypot(1.0) - sigma * secant
}

/// Inverse of [`conformal_tan`] by Newton's method (eq. 19-21).
fn geodetic_tan(tau_conformal: f64) -> f64 {
    // Quadratic convergence from an error of order e^2: three steps already
    // reach the precision of f64, the others are margin.
    (0..5).fold(tau_conformal, |tau, _| {
        let current = conformal_tan(tau);
        tau + (tau_conformal - current) / current.hypot(1.0) * (1.0 + (1.0 - E2) * tau * tau)
            / ((1.0 - E2) * tau.hypot(1.0))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Close enough to turn an angular error into a distance.
    const METERS_PER_DEGREE: f64 = SEMI_MAJOR_AXIS * std::f64::consts::PI / 180.0;

    /// The accuracy the module documentation claims.
    const TOLERANCE_METERS: f64 = 1e-6;

    fn projection(meridian: f64, scale: f64, easting: f64, northing: f64) -> TransverseMercator {
        match TransverseMercator::new(meridian, scale, easting, northing) {
            Ok(projection) => projection,
            Err(err) => panic!("{err}"),
        }
    }

    struct Vector {
        line: &'static str,
        projection: TransverseMercator,
        geographic: LatLon,
        grid: GridPoint,
    }

    /// Computed from the definition of the projection at 40 digits, not from
    /// these series: see the script next to the file.
    fn golden_vectors() -> Vec<Vector> {
        include_str!("../tests/fixtures/transverse_mercator.csv")
            .lines()
            .skip(1)
            .map(|line| {
                let numbers: Vec<f64> = line
                    .split(',')
                    .skip(1)
                    .map(|field| match field.parse() {
                        Ok(number) => number,
                        Err(err) => panic!("{field:?} in {line}: {err}"),
                    })
                    .collect();
                let [
                    meridian,
                    scale,
                    easting,
                    northing,
                    latitude,
                    longitude,
                    x,
                    y,
                ] = numbers[..]
                else {
                    panic!("wrong number of fields: {line}");
                };
                Vector {
                    line,
                    projection: projection(meridian, scale, easting, northing),
                    geographic: LatLon {
                        latitude,
                        longitude,
                    },
                    grid: GridPoint { x, y },
                }
            })
            .collect()
    }

    fn grid_distance(a: GridPoint, b: GridPoint) -> f64 {
        (a.x - b.x).hypot(a.y - b.y)
    }

    fn ground_distance(a: LatLon, b: LatLon) -> f64 {
        let east = wrap_degrees(a.longitude - b.longitude) * a.latitude.to_radians().cos();
        (a.latitude - b.latitude).hypot(east) * METERS_PER_DEGREE
    }

    #[test]
    fn forward_matches_the_golden_vectors() {
        let vectors = golden_vectors();
        assert_eq!(vectors.len(), 224);
        for vector in vectors {
            let error = grid_distance(vector.projection.to_grid(vector.geographic), vector.grid);
            assert!(error < TOLERANCE_METERS, "{error} m off: {}", vector.line);
        }
    }

    #[test]
    fn inverse_matches_the_golden_vectors() {
        for vector in golden_vectors() {
            let found = vector.projection.to_lat_lon(vector.grid);
            let error = ground_distance(found, vector.geographic);
            assert!(error < TOLERANCE_METERS, "{error} m off: {}", vector.line);
        }
    }

    /// Both round trips over a grid of points, for projections around the globe.
    #[test]
    fn round_trips_return_to_the_start() {
        for meridian in [-180.0, -117.0, 0.0, 33.0, 177.0, 180.0] {
            let projection = projection(meridian, 0.9996, -99_517.0, -4_998_115.0);
            for latitude in (-89..=89).map(f64::from) {
                for offset in (-30..=30).map(f64::from) {
                    let start = LatLon {
                        latitude,
                        longitude: wrap_degrees(meridian + offset),
                    };
                    let grid = projection.to_grid(start);
                    let back = projection.to_lat_lon(grid);
                    assert!(ground_distance(start, back) < TOLERANCE_METERS, "{start:?}");
                    assert!((-180.0..180.0).contains(&back.longitude), "{back:?}");
                    let again = projection.to_grid(back);
                    assert!(grid_distance(grid, again) < TOLERANCE_METERS, "{start:?}");
                }
            }
        }
    }

    #[test]
    fn poles_survive_a_round_trip() {
        let projection = projection(33.0, 1.0, 0.0, 0.0);
        for latitude in [-90.0, 90.0] {
            let grid = projection.to_grid(LatLon {
                latitude,
                longitude: 40.0,
            });
            assert!(grid.x.abs() < TOLERANCE_METERS, "{grid:?}");
            let back = projection.to_lat_lon(grid);
            assert!((back.latitude - latitude).abs() * METERS_PER_DEGREE < TOLERANCE_METERS);
        }
    }

    #[test]
    fn new_rejects_parameters_that_define_no_projection() {
        for (meridian, scale, easting, northing) in [
            (f64::NAN, 1.0, 0.0, 0.0),
            (180.5, 1.0, 0.0, 0.0),
            (0.0, 0.0, 0.0, 0.0),
            (0.0, -1.0, 0.0, 0.0),
            (0.0, f64::INFINITY, 0.0, 0.0),
            (0.0, 1.0, f64::NAN, 0.0),
            (0.0, 1.0, 0.0, f64::NEG_INFINITY),
        ] {
            assert!(TransverseMercator::new(meridian, scale, easting, northing).is_err());
        }
    }
}
