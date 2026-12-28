//! What the Lua side reads from the engine, and what of it the contract reports.
//! The rules are described in `docs/dcs.md`.

use minerva_server::{GroupId, UnitId, proto};

use crate::route::Route;

/// A point on the map in the contract's axes. DCS has `x` pointing north and,
/// depending on the function, `y` or `z` pointing east; the names keep the two
/// apart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Planar {
    pub east: f64,
    pub north: f64,
}

impl Planar {
    pub fn distance(self, other: Planar) -> f64 {
        (self.east - other.east).hypot(self.north - other.north)
    }
}

/// A DCS Vec3: `x` north, `y` up, `z` east.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub fn planar(self) -> Planar {
        Planar {
            east: self.z,
            north: self.x,
        }
    }

    pub fn is_finite(self) -> bool {
        [self.x, self.y, self.z].iter().all(|c| c.is_finite())
    }
}

/// `Group.Category`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Airplane,
    Helicopter,
    Ground,
    Ship,
    Train,
}

impl TryFrom<i64> for Category {
    type Error = String;

    fn try_from(value: i64) -> Result<Self, String> {
        match value {
            0 => Ok(Category::Airplane),
            1 => Ok(Category::Helicopter),
            2 => Ok(Category::Ground),
            3 => Ok(Category::Ship),
            4 => Ok(Category::Train),
            other => Err(format!("unknown group category {other}")),
        }
    }
}

/// The side a DCS coalition id stands for. An airbase whose ownership is
/// disputed has an id of its own (3), which no side corresponds to.
pub fn side(coalition: i64) -> proto::Side {
    match coalition {
        0 => proto::Side::Independent,
        1 => proto::Side::Opfor,
        2 => proto::Side::Blufor,
        _ => proto::Side::Unspecified,
    }
}

/// Mission files can hold names in any encoding while the contract needs UTF-8.
/// Bytes that are not are escaped rather than replaced, so that two different
/// names do not become the same id.
pub fn text(bytes: &[u8]) -> String {
    bytes.utf8_chunks().fold(String::new(), |mut text, chunk| {
        text.push_str(chunk.valid());
        for byte in chunk.invalid() {
            text.push_str(&format!("\\x{byte:02X}"));
        }
        text
    })
}

/// One unit as read from the engine.
#[derive(Debug, Clone, PartialEq)]
pub struct UnitSnapshot {
    pub name: UnitId,
    pub type_name: String,
    pub position: Vec3,
    /// Unit vector out of the front of the unit.
    pub forward: Vec3,
    pub velocity: Vec3,
    pub life: f64,
    /// `life` of the undamaged unit.
    pub full_life: f64,
    /// 1 for full internal tanks, more with external ones.
    pub fuel: f64,
    pub is_player: bool,
    pub is_infantry: bool,
    pub in_air: bool,
}

/// One group as read from the engine, with its living, activated units.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupSnapshot {
    /// The group's name exactly as DCS spells it, which looking it up again takes.
    pub name: Vec<u8>,
    pub coalition: i64,
    pub category: Category,
    pub units: Vec<UnitSnapshot>,
}

impl GroupSnapshot {
    pub fn id(&self) -> GroupId {
        text(&self.name).into()
    }

    /// The unit that stands for the whole group: DCS routes a group by its first
    /// unit. `None` if nothing of the group is in the mission.
    pub fn leader(&self) -> Option<&UnitSnapshot> {
        self.units.iter().find(|unit| unit.position.is_finite())
    }

    /// Whether any of its units is a player's, not only the leader.
    pub fn has_player(&self) -> bool {
        self.units.iter().any(|unit| unit.is_player)
    }

    /// The group and its units as the contract reports them. `route` is what the
    /// group was last ordered to do, as DCS does not tell.
    pub fn report(&self, route: Option<&Route>) -> (proto::Group, Vec<proto::Unit>) {
        let id = String::from(self.id());
        let waypoints: Vec<_> = route
            .into_iter()
            .flat_map(Route::remaining)
            .map(|waypoint| proto::Waypoint {
                r#type: proto::WaypointType::Move as i32,
                position: Some(position(waypoint.at, waypoint.altitude)),
            })
            .collect();
        let units: Vec<_> = self
            .units
            .iter()
            // Nothing sensible can be shown for a unit that is nowhere.
            .filter(|unit| unit.position.is_finite())
            .map(|unit| self.report_unit(unit, &id))
            .collect();
        let group = proto::Group {
            name: id.clone(),
            id,
            side: side(self.coalition) as i32,
            readiness: Some(proto::GroupReadiness {
                fuel_state: self.fuel(),
                ammo_state: 1.0,
                health_state: ceil_to(mean(self.units.iter().map(health)), 1e-3) as f32,
            }),
            has_task: !waypoints.is_empty(),
            waypoints,
            units: Vec::new(),
            player_controlled: self.leader().is_some_and(|leader| leader.is_player),
        };
        (group, units)
    }

    fn fuel(&self) -> f32 {
        match self.category {
            Category::Airplane | Category::Helicopter => {
                let fuel = self.units.iter().map(|unit| fraction(unit.fuel));
                round_to(mean(fuel), 1e-3) as f32
            }
            Category::Ground | Category::Ship | Category::Train => 1.0,
        }
    }

    fn report_unit(&self, unit: &UnitSnapshot, group_id: &str) -> proto::Unit {
        let category = match self.category {
            Category::Airplane => proto::UnitCategory::Plane,
            Category::Helicopter => proto::UnitCategory::Helicopter,
            Category::Ground if unit.is_infantry => proto::UnitCategory::Infantry,
            Category::Ground | Category::Train => proto::UnitCategory::Vehicle,
            Category::Ship => proto::UnitCategory::Ship,
        };
        proto::Unit {
            id: unit.name.to_string(),
            group_id: group_id.to_string(),
            category: category as i32,
            r#type: unit.type_name.clone(),
            state: Some(proto::UnitState {
                position: Some(position(unit.position.planar(), unit.position.y)),
                orientation: Some(proto::Orientation {
                    direction: heading(unit.forward),
                    ..Default::default()
                }),
                velocity: Some(proto::Velocity {
                    x: round_to(finite(unit.velocity.z), 1e-2) as f32,
                    y: round_to(finite(unit.velocity.x), 1e-2) as f32,
                    z: round_to(finite(unit.velocity.y), 1e-2) as f32,
                }),
                health: Some(proto::HealthState {
                    health: ceil_to(health(unit), 1e-3) as f32,
                    damage_effects: Vec::new(),
                }),
                loadout: None,
            }),
        }
    }
}

/// Values are rounded because the cache only tells subscribers about groups that
/// changed, and engine floats jitter for a unit that stands still.
fn round_to(value: f64, step: f64) -> f64 {
    // Multiplying by the inverse gives 0.3 rather than 0.30000000000000004.
    let inverse = (1.0 / step).round();
    (value * inverse).round() / inverse
}

/// For health, so that a unit that is barely alive does not report as destroyed.
fn ceil_to(value: f64, step: f64) -> f64 {
    let inverse = (1.0 / step).round();
    (value * inverse).ceil() / inverse
}

fn position(at: Planar, altitude: f64) -> proto::Position {
    proto::Position {
        x: round_to(at.east, 0.1),
        y: round_to(at.north, 0.1),
        z: round_to(altitude, 0.1),
    }
}

/// Degrees clockwise from grid north, in `[0, 360)`.
fn heading(forward: Vec3) -> f32 {
    let degrees = finite(forward.z.atan2(forward.x).to_degrees());
    // Reduced after rounding, which can turn 359.96 into 360.
    (round_to(degrees, 0.1).rem_euclid(360.0)) as f32
}

/// Replaces what is not a number by 0. NaN differs from itself, so a group with
/// one in it would count as changed every time it is read.
fn finite(value: f64) -> f64 {
    if value.is_finite() { value } else { 0.0 }
}

/// Clamps to `[0, 1]`; what is not a number counts as nothing.
fn fraction(value: f64) -> f64 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

fn health(unit: &UnitSnapshot) -> f64 {
    fraction(unit.life / unit.full_life)
}

/// 1 if there is nothing to average.
fn mean(values: impl Iterator<Item = f64>) -> f64 {
    let (sum, count) = values.fold((0.0, 0_u32), |(sum, count), v| (sum + v, count + 1));
    if count == 0 {
        1.0
    } else {
        sum / f64::from(count)
    }
}

/// An entry of `world.getAirbases()`.
#[derive(Debug, Clone, PartialEq)]
pub struct Airbase {
    pub name: String,
    /// `Airbase.Category`: 0 airdrome, 1 helipad or FARP, 2 ship.
    pub category: i64,
    pub coalition: i64,
    pub position: Vec3,
}

/// `None` for a ship, which is a unit of a group and moves.
pub fn location(airbase: &Airbase) -> Option<proto::Location> {
    const AIRDROME: i64 = 0;
    const HELIPAD: i64 = 1;
    let capabilities = match airbase.category {
        AIRDROME => vec![proto::Capability::Airport as i32],
        HELIPAD => Vec::new(),
        _ => return None,
    };
    airbase.position.is_finite().then(|| proto::Location {
        id: airbase.name.clone(),
        name: airbase.name.clone(),
        capabilities,
        position: Some(position(airbase.position.planar(), airbase.position.y)),
        owner: side(airbase.coalition) as i32,
        ..Default::default()
    })
}

/// Wind as a velocity vector, which is what `atmosphere.getWind` returns.
/// Overcast stays 0: DCS does not report it.
pub fn weather(wind: Vec3) -> proto::Weather {
    let Planar { east, north } = wind.planar();
    proto::Weather {
        overcast: 0.0,
        wind_speed: round_to(finite(east.hypot(north)), 1e-2) as f32,
        wind_direction: finite(north.atan2(east)) as f32,
    }
}

/// The Unix time of midnight on a mission's date, read as if it were UTC.
pub fn midnight(year: i64, month: i64, day: i64) -> Result<i64, String> {
    if !(1..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err(format!("invalid mission date {year}-{month}-{day}"));
    }
    // Howard Hinnant's `days_from_civil`, for years after 0.
    // <https://howardhinnant.github.io/date_algorithms.html>
    let y = if month <= 2 { year - 1 } else { year };
    let era = y / 400;
    let year_of_era = y - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    Ok((era * 146_097 + day_of_era - 719_468) * 86_400)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn unit(name: &str) -> UnitSnapshot {
        UnitSnapshot {
            name: name.into(),
            type_name: "T-72B".to_string(),
            position: Vec3 {
                x: 100.04,
                y: 20.0,
                z: -300.06,
            },
            forward: Vec3 {
                x: 0.0,
                y: 0.0,
                z: 1.0,
            },
            velocity: Vec3 {
                x: 1.0,
                y: 2.0,
                z: 3.0,
            },
            life: 5.0,
            full_life: 10.0,
            fuel: 1.0,
            is_player: false,
            is_infantry: false,
            in_air: false,
        }
    }

    pub(crate) fn group(category: Category, units: Vec<UnitSnapshot>) -> GroupSnapshot {
        GroupSnapshot {
            name: b"Alpha".to_vec(),
            coalition: 2,
            category,
            units,
        }
    }

    fn unit_state(unit: &proto::Unit) -> &proto::UnitState {
        match &unit.state {
            Some(state) => state,
            None => panic!("no state"),
        }
    }

    fn fuel(category: Category, amounts: &[f64]) -> f32 {
        let units = amounts
            .iter()
            .map(|&fuel| UnitSnapshot { fuel, ..unit("u") })
            .collect();
        group(category, units).fuel()
    }

    #[test]
    fn swaps_the_axes_to_the_contracts() {
        let (reported, units) = group(Category::Ground, vec![unit("u")]).report(None);
        assert_eq!(
            (reported.id.as_str(), reported.name.as_str()),
            ("Alpha", "Alpha")
        );
        assert_eq!(reported.side, proto::Side::Blufor as i32);
        let state = unit_state(&units[0]);
        assert_eq!(
            state.position,
            Some(proto::Position {
                x: -300.1,
                y: 100.0,
                z: 20.0
            })
        );
        assert_eq!(
            state.velocity,
            Some(proto::Velocity {
                x: 3.0,
                y: 1.0,
                z: 2.0
            })
        );
        assert_eq!(state.orientation.map(|o| o.direction), Some(90.0));
        assert_eq!(state.health.as_ref().map(|h| h.health), Some(0.5));
    }

    #[test]
    fn headings_run_clockwise_from_north() {
        let facing = |north: f64, east: f64| {
            heading(Vec3 {
                x: north,
                y: 0.0,
                z: east,
            })
        };
        assert_eq!(facing(1.0, 0.0), 0.0);
        assert_eq!(facing(0.0, 1.0), 90.0);
        assert_eq!(facing(-1.0, 0.0), 180.0);
        assert_eq!(facing(0.0, -1.0), 270.0);
        // Rounds to north, not to 360.
        assert_eq!(facing(1.0, -1e-6), 0.0);
    }

    #[test]
    fn maps_categories() {
        let category = |category, is_infantry| {
            let unit = UnitSnapshot {
                is_infantry,
                ..unit("u")
            };
            group(category, vec![unit]).report(None).1[0].category()
        };
        use proto::UnitCategory as Reported;
        assert_eq!(category(Category::Airplane, false), Reported::Plane);
        assert_eq!(category(Category::Helicopter, false), Reported::Helicopter);
        assert_eq!(category(Category::Ground, true), Reported::Infantry);
        assert_eq!(category(Category::Ground, false), Reported::Vehicle);
        assert_eq!(category(Category::Ship, false), Reported::Ship);
        assert_eq!(category(Category::Train, false), Reported::Vehicle);
        for (id, expected) in [
            (0, Category::Airplane),
            (1, Category::Helicopter),
            (2, Category::Ground),
            (3, Category::Ship),
            (4, Category::Train),
        ] {
            assert_eq!(Category::try_from(id), Ok(expected));
        }
        assert!(Category::try_from(5).is_err());
    }

    #[test]
    fn maps_coalitions() {
        assert_eq!(side(0), proto::Side::Independent);
        assert_eq!(side(1), proto::Side::Opfor);
        assert_eq!(side(2), proto::Side::Blufor);
        assert_eq!(side(3), proto::Side::Unspecified);
    }

    #[test]
    fn fuel_is_an_average_for_aircraft_only() {
        assert_eq!(fuel(Category::Airplane, &[0.5, 1.9]), 0.75);
        assert_eq!(fuel(Category::Helicopter, &[0.25]), 0.25);
        assert_eq!(fuel(Category::Ground, &[0.5]), 1.0);
        assert_eq!(fuel(Category::Airplane, &[]), 1.0);
    }

    #[test]
    fn a_living_unit_never_reports_as_destroyed() {
        let barely = UnitSnapshot {
            life: 0.000_1,
            ..unit("u")
        };
        assert_eq!(ceil_to(health(&barely), 1e-3), 0.001);
        // 0 of 0 is not a number.
        let broken = UnitSnapshot {
            life: 0.0,
            full_life: 0.0,
            ..unit("u")
        };
        assert_eq!(health(&broken), 0.0);
    }

    #[test]
    fn a_unit_without_a_position_is_left_out() {
        let nowhere = UnitSnapshot {
            position: Vec3 {
                x: f64::NAN,
                ..Vec3::default()
            },
            ..unit("lost")
        };
        let group = group(Category::Ground, vec![nowhere, unit("u")]);
        assert_eq!(group.leader().map(|u| u.name.as_str()), Some("u"));
        assert_eq!(group.report(None).1.len(), 1);
    }

    #[test]
    fn a_group_is_player_controlled_if_a_player_leads_it() {
        let player = UnitSnapshot {
            is_player: true,
            ..unit("p")
        };
        let led = group(Category::Airplane, vec![player.clone(), unit("u")]);
        assert!(led.report(None).0.player_controlled);
        let joined = group(Category::Airplane, vec![unit("u"), player]);
        assert!(!joined.report(None).0.player_controlled);
        assert!(joined.has_player());
    }

    #[test]
    fn values_that_are_not_numbers_do_not_reach_clients() {
        let nan = Vec3 {
            x: f64::NAN,
            y: f64::INFINITY,
            z: f64::NEG_INFINITY,
        };
        let broken = UnitSnapshot {
            forward: nan,
            velocity: nan,
            life: f64::NAN,
            fuel: f64::NAN,
            ..unit("u")
        };
        let group = group(Category::Airplane, vec![broken]);
        assert_eq!(group.report(None), group.report(None));
        let state = unit_state(&group.report(None).1[0]).clone();
        assert_eq!(state.velocity, Some(proto::Velocity::default()));
        assert_eq!(state.orientation, Some(proto::Orientation::default()));
        assert_eq!(weather(nan), proto::Weather::default());
    }

    #[test]
    fn names_that_are_not_utf8_stay_distinct() {
        assert_eq!(text("Ёлка".as_bytes()), "Ёлка");
        assert_eq!(text(b"a\xFFb"), "a\\xFFb");
        assert_ne!(text(b"\xFE"), text(b"\xFF"));
    }

    #[test]
    fn locations_are_airdromes_and_farps() {
        let airbase = |category, coalition| Airbase {
            name: "Batumi".to_string(),
            category,
            coalition,
            position: Vec3 {
                x: -355_000.0,
                y: 10.0,
                z: 617_000.0,
            },
        };
        let Some(airdrome) = location(&airbase(0, 1)) else {
            panic!("an airdrome is a location")
        };
        assert_eq!(airdrome.id, "Batumi");
        assert_eq!(airdrome.owner(), proto::Side::Opfor);
        assert_eq!(airdrome.capabilities, [proto::Capability::Airport as i32]);
        assert_eq!(airdrome.position.map(|p| p.x), Some(617_000.0));
        assert_eq!(
            location(&airbase(1, 3)).map(|farp| (farp.capabilities.len(), farp.owner)),
            Some((0, 0))
        );
        assert_eq!(location(&airbase(2, 2)), None);
    }

    #[test]
    fn wind_blows_towards_its_vector() {
        let wind = weather(Vec3 {
            x: 3.0,
            y: 0.0,
            z: 0.0,
        });
        assert_eq!(wind.wind_speed, 3.0);
        assert_eq!(wind.wind_direction, std::f32::consts::FRAC_PI_2);
    }

    #[test]
    fn midnight_matches_known_instants() {
        assert_eq!(midnight(1970, 1, 1), Ok(0));
        assert_eq!(midnight(2026, 1, 1), Ok(1_767_225_600));
        assert_eq!(midnight(1944, 6, 6), Ok(-806_976_000));
        assert_eq!(midnight(2016, 2, 29), Ok(1_456_704_000));
        for (year, month, day) in [(0, 1, 1), (2020, 13, 1), (2020, 0, 1), (2020, 1, 32)] {
            assert!(midnight(year, month, day).is_err());
        }
    }
}
