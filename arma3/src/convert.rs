//! Arma value -> protocol/domain type conversions. Kept out of `lib.rs` so
//! the command handlers stay focused on wiring, not data munging.

use minerva_server::proto;

pub fn side_from_str(side: &str) -> Result<proto::Side, String> {
    match side {
        "WEST" => Ok(proto::Side::Blufor),
        "EAST" => Ok(proto::Side::Opfor),
        "GUER" => Ok(proto::Side::Independent),
        "CIV" => Ok(proto::Side::Civilian),
        other => Err(format!("unknown side: {other}")),
    }
}

pub fn unit_category_from_str(kind: &str) -> proto::UnitCategory {
    match kind {
        "INFANTRY" => proto::UnitCategory::Infantry,
        "VEHICLE" => proto::UnitCategory::Vehicle,
        "SHIP" => proto::UnitCategory::Ship,
        "PLANE" => proto::UnitCategory::Plane,
        "HELICOPTER" => proto::UnitCategory::Helicopter,
        _ => proto::UnitCategory::Unspecified,
    }
}

/// One entry of a group's route as SQF sends it.
enum RouteStep {
    /// A place the group is sent to.
    Destination(proto::Waypoint),
    /// The marker that makes a patrol repeat. It sits on top of the route's
    /// first point, so reporting it would draw a destination that does not exist.
    Cycle,
    /// A point `fnc_addRoute.sqf` put on the way to the next destination to
    /// break up a long leg. Nobody ordered it, so it is not reported.
    Via,
    /// What `fnc_executeCommand.sqf`'s "stop" leaves behind to hold the group
    /// in place. It is the absence of orders, not one to report.
    Stop,
}

fn route_step((waypoint_type, position): (String, [f64; 3])) -> RouteStep {
    match waypoint_type.as_str() {
        "CYCLE" => RouteStep::Cycle,
        "VIA" => RouteStep::Via,
        "STOP" => RouteStep::Stop,
        destination => RouteStep::Destination(proto::Waypoint {
            r#type: waypoint_type_from_str(destination) as i32,
            position: Some(position_from_asl(position)),
        }),
    }
}

/// What a group still has to do, as the protocol reports it.
#[derive(Debug, Default, PartialEq)]
pub struct Orders {
    pub has_task: bool,
    pub waypoints: Vec<proto::Waypoint>,
}

/// `route` is the group's waypoints from Arma index 1 on (index 0 is an
/// implicit start waypoint that SQF leaves out), and `current` is
/// `currentWaypoint`, which counts index 0. Arma keeps completed waypoints and
/// moves `current` past the last one when the route is done, so what comes
/// before `current` is history, except on a route that repeats.
///
/// A supporter that has caught up has no waypoint left but is still under
/// orders, hence `is_supporting`.
pub fn orders_from_route(
    is_supporting: bool,
    current: i64,
    route: Vec<(String, [f64; 3])>,
) -> Orders {
    let completed = usize::try_from(current - 1).unwrap_or(0);
    let steps: Vec<RouteStep> = route.into_iter().map(route_step).collect();
    let pending = || steps.iter().skip(completed);

    let has_task = is_supporting || pending().any(|step| !matches!(step, RouteStep::Stop));
    let repeats = pending().any(|step| matches!(step, RouteStep::Cycle));
    let first_reported = if repeats { 0 } else { completed };
    let waypoints = steps
        .into_iter()
        .skip(first_reported)
        .filter_map(|step| match step {
            RouteStep::Destination(waypoint) => Some(waypoint),
            RouteStep::Cycle | RouteStep::Via | RouteStep::Stop => None,
        })
        .collect();
    Orders {
        has_task,
        waypoints,
    }
}

fn waypoint_type_from_str(waypoint_type: &str) -> proto::WaypointType {
    match waypoint_type {
        "MOVE" => proto::WaypointType::Move,
        "SAD" => proto::WaypointType::Attack,
        // HOLD is what DefendZone places: stay at the spot and guard it.
        "GUARD" | "HOLD" => proto::WaypointType::Guard,
        "LOITER" => proto::WaypointType::Loiter,
        _ => proto::WaypointType::Unspecified,
    }
}

/// `getDamage`/`damage` report 0 (undamaged) to 1 (destroyed); the protocol
/// reports health the other way around.
pub fn health_from_damage(damage: f32) -> f32 {
    (1.0 - damage).clamp(0.0, 1.0)
}

pub fn position_from_asl(pos: [f64; 3]) -> proto::Position {
    proto::Position {
        x: pos[0],
        y: pos[1],
        z: pos[2],
    }
}

/// Builds a [`proto::Location`] from a map location's `CfgLocationTypes` class,
/// the type `fnc_pushLocations.sqf` also gives the airfields it adds. Only an
/// airport maps to a capability: no other type says what a place can do.
/// Nothing in the map config says who holds a place, so `owner` stays unset.
pub fn location_from_parts(
    id: String,
    location_type: &str,
    name: String,
    pos_asl: [f64; 3],
) -> proto::Location {
    let capabilities = match location_type {
        "Airport" => vec![proto::Capability::Airport as i32],
        _ => Vec::new(),
    };
    proto::Location {
        id,
        name,
        capabilities,
        position: Some(position_from_asl(pos_asl)),
        ..Default::default()
    }
}

/// Builds the `Unit` embedded in a `group:upsert` call. `group_id` is left
/// empty: the server fills it in from the containing group
/// (`StateCache::upsert_group_with_units`), so a unit embedded in a group's
/// upsert can't disagree with which group it's actually in.
#[allow(clippy::too_many_arguments)]
pub fn unit_from_parts(
    id: String,
    kind: &str,
    unit_type: String,
    pos_asl: [f64; 3],
    dir: f32,
    velocity: [f32; 3],
    damage: f32,
) -> proto::Unit {
    proto::Unit {
        id,
        group_id: String::new(),
        category: unit_category_from_str(kind) as i32,
        r#type: unit_type,
        state: Some(proto::UnitState {
            position: Some(position_from_asl(pos_asl)),
            orientation: Some(proto::Orientation {
                direction: dir,
                pitch: 0.0,
                roll: 0.0,
            }),
            velocity: Some(proto::Velocity {
                x: velocity[0],
                y: velocity[1],
                z: velocity[2],
            }),
            health: Some(proto::HealthState {
                health: health_from_damage(damage),
                damage_effects: Vec::new(),
            }),
            loadout: None,
        }),
    }
}

/// `wind` reports a `[x, y, z]` vector in m/s (x: west-east, y: south-north,
/// z: always 0 -- wind is horizontal-only) of the air's own movement: positive
/// x is wind blowing to the east (see `setWind`). The protocol wants speed and
/// the direction the wind blows towards (radians, counterclockwise from east)
/// separately, so this is a plain change to polar coordinates.
pub fn wind_speed_direction(wind: [f32; 3]) -> (f32, f32) {
    let [x, y, _z] = wind;
    (x.hypot(y), y.atan2(x))
}

/// Converts an Arma `date` array (`[year, month, day, hour, minute]`) to a
/// unix timestamp (seconds, truncated to the minute — `date` has no
/// second-level precision).
pub fn unix_time_from_arma_date(date: [i64; 5]) -> i64 {
    let [year, month, day, hour, minute] = date;
    days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60
}

/// Howard Hinnant's `days_from_civil`: days since the unix epoch for a
/// proleptic-Gregorian calendar date. <https://howardhinnant.github.io/date_algorithms.html>
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = (m + 9) % 12; // [0, 11]
    let doy = (153 * mp + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_from_str_maps_known_sides() {
        assert_eq!(side_from_str("WEST"), Ok(proto::Side::Blufor));
        assert_eq!(side_from_str("EAST"), Ok(proto::Side::Opfor));
        assert_eq!(side_from_str("GUER"), Ok(proto::Side::Independent));
        assert_eq!(side_from_str("CIV"), Ok(proto::Side::Civilian));
        assert!(side_from_str("LOGIC").is_err());
    }

    #[test]
    fn unit_category_from_str_defaults_to_unspecified() {
        assert_eq!(
            unit_category_from_str("INFANTRY"),
            proto::UnitCategory::Infantry
        );
        assert_eq!(unit_category_from_str("SHIP"), proto::UnitCategory::Ship);
        assert_eq!(
            unit_category_from_str("SUBMARINE"),
            proto::UnitCategory::Unspecified
        );
    }

    /// A route whose waypoints are told apart by their x: 1.0, 2.0, ...
    fn route(types: &[&str]) -> Vec<(String, [f64; 3])> {
        (1..)
            .zip(types)
            .map(|(x, waypoint_type)| (waypoint_type.to_string(), [f64::from(x), 0.0, 0.0]))
            .collect()
    }

    fn orders(is_supporting: bool, current: i64, types: &[&str]) -> (bool, Vec<f64>) {
        let orders = orders_from_route(is_supporting, current, route(types));
        let xs = orders
            .waypoints
            .iter()
            .filter_map(|waypoint| waypoint.position.map(|position| position.x))
            .collect();
        (orders.has_task, xs)
    }

    #[test]
    fn waypoint_types_are_mapped() {
        for (arma, expected) in [
            ("MOVE", proto::WaypointType::Move),
            ("SAD", proto::WaypointType::Attack),
            ("GUARD", proto::WaypointType::Guard),
            ("HOLD", proto::WaypointType::Guard),
            ("LOITER", proto::WaypointType::Loiter),
            ("GETIN", proto::WaypointType::Unspecified),
        ] {
            let orders = orders_from_route(false, 1, route(&[arma]));
            let types: Vec<_> = orders.waypoints.iter().map(|w| w.r#type()).collect();
            assert_eq!(types, vec![expected], "{arma}");
        }
    }

    #[test]
    fn completed_waypoints_are_not_reported() {
        let patrol = ["MOVE", "MOVE", "MOVE"];
        assert_eq!(orders(false, 1, &patrol), (true, vec![1.0, 2.0, 3.0]));
        assert_eq!(orders(false, 3, &patrol), (true, vec![3.0]));
        assert_eq!(orders(false, 4, &patrol), (false, vec![]));
    }

    #[test]
    fn odd_waypoint_indices_are_tolerated() {
        // 0 is the implicit start waypoint: everything is still ahead. An index
        // far past the end can be seen just after waypoints were deleted.
        assert_eq!(orders(false, 0, &["MOVE"]), (true, vec![1.0]));
        assert_eq!(orders(false, -1, &["MOVE"]), (true, vec![1.0]));
        assert_eq!(orders(false, 9, &["MOVE"]), (false, vec![]));
        assert_eq!(orders(false, 0, &[]), (false, vec![]));
    }

    #[test]
    fn looped_route_stays_whole() {
        let looped = ["MOVE", "MOVE", "CYCLE"];
        for current in 1..=3 {
            assert_eq!(orders(false, current, &looped), (true, vec![1.0, 2.0]));
        }
    }

    #[test]
    fn stopped_group_is_idle() {
        assert_eq!(orders(false, 1, &["STOP"]), (false, vec![]));
        // Something the mission queued behind it is still an order.
        assert_eq!(orders(false, 1, &["STOP", "MOVE"]), (true, vec![2.0]));
    }

    #[test]
    fn via_points_are_not_reported() {
        // A patrol of two points, 2.0 and 5.0, with its long legs split.
        let split = ["VIA", "MOVE", "VIA", "VIA", "MOVE"];
        for current in 1..=2 {
            assert_eq!(orders(false, current, &split), (true, vec![2.0, 5.0]));
        }
        // On the way to the second one, whichever part of the leg it is on.
        for current in 3..=5 {
            assert_eq!(orders(false, current, &split), (true, vec![5.0]));
        }
        assert_eq!(orders(false, 6, &split), (false, vec![]));
    }

    #[test]
    fn looped_route_with_via_points_stays_whole() {
        let looped = ["VIA", "MOVE", "VIA", "MOVE", "VIA", "CYCLE"];
        for current in 1..=6 {
            assert_eq!(orders(false, current, &looped), (true, vec![2.0, 4.0]));
        }
    }

    #[test]
    fn support_is_a_task_even_with_no_leg_left() {
        assert_eq!(orders(true, 2, &["MOVE"]), (true, vec![]));
        assert_eq!(orders(true, 1, &["MOVE"]), (true, vec![1.0]));
    }

    #[test]
    fn location_from_parts_claims_only_airports() {
        let capabilities = |location_type| {
            location_from_parts("id".to_string(), location_type, String::new(), [0.0; 3])
                .capabilities
        };
        assert_eq!(
            capabilities("Airport"),
            vec![proto::Capability::Airport as i32]
        );
        assert!(capabilities("NameCity").is_empty());
    }

    #[test]
    fn health_from_damage_inverts_and_clamps() {
        assert_eq!(health_from_damage(0.0), 1.0);
        assert_eq!(health_from_damage(1.0), 0.0);
        assert_eq!(health_from_damage(0.25), 0.75);
        assert_eq!(health_from_damage(1.5), 0.0);
        assert_eq!(health_from_damage(-0.5), 1.0);
    }

    #[test]
    fn wind_speed_direction_matches_common_headings() {
        let (speed, direction) = wind_speed_direction([1.0, 0.0, 0.0]);
        assert!((speed - 1.0).abs() < 1e-6);
        assert!(direction.abs() < 1e-6); // due east -> 0 radians

        let (speed, direction) = wind_speed_direction([0.0, 1.0, 0.0]);
        assert!((speed - 1.0).abs() < 1e-6);
        assert!((direction - std::f32::consts::FRAC_PI_2).abs() < 1e-6); // due north -> pi/2

        // Blowing to the south-west gives that direction, not where it comes from.
        let (_, direction) = wind_speed_direction([-1.0, -1.0, 0.0]);
        assert!((direction + 3.0 * std::f32::consts::FRAC_PI_4).abs() < 1e-6);
    }

    #[test]
    fn unix_time_from_arma_date_matches_known_instant() {
        // 2026-01-01 00:00 UTC
        assert_eq!(unix_time_from_arma_date([2026, 1, 1, 0, 0]), 1_767_225_600);
        // unix epoch itself
        assert_eq!(unix_time_from_arma_date([1970, 1, 1, 0, 0]), 0);
    }
}
