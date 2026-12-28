//! Builds the tables DCS's controllers take, as plain data. The formats are those
//! of the Hoggit wiki (`DCS_task_mission`, `DCS_task_orbit`, `DCS_task_hold`,
//! `DCS_command_stopRoute`); what of them has never been tried in the game is
//! listed in `docs/dcs.md`.
//!
//! There is one set of functions per category rather than one for all, so that
//! an aircraft route without altitudes, or a ground order an aircraft would not
//! understand, cannot be written down.

use crate::model::Planar;

/// Speeds asked for, in m/s. DCS wants one per waypoint and a client gives none.
/// The AI cannot exceed what the vehicle is capable of.
const GROUND_SPEED: f64 = 10.0;
const SHIP_SPEED: f64 = 10.0;
const HELICOPTER_SPEED: f64 = 50.0;
const PLANE_SPEED: f64 = 150.0;

/// A Lua value.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Bool(bool),
    Number(f64),
    Text(&'static str),
    Table(Vec<(&'static str, Node)>),
    List(Vec<Node>),
}

/// One call to make on a group's controller.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Replaces everything the group was doing.
    SetTask(Node),
    /// Takes effect at once and leaves the task alone.
    SetCommand(Node),
    /// Leaves the group without a task.
    ResetTask,
}

impl Step {
    /// The controller's method and its argument.
    pub fn call(&self) -> (&'static str, Option<&Node>) {
        match self {
            Step::SetTask(task) => ("setTask", Some(task)),
            Step::SetCommand(command) => ("setCommand", Some(command)),
            Step::ResetTask => ("resetTask", None),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aircraft {
    Plane,
    Helicopter,
}

impl Aircraft {
    fn speed(self) -> f64 {
        match self {
            Aircraft::Plane => PLANE_SPEED,
            Aircraft::Helicopter => HELICOPTER_SPEED,
        }
    }
}

/// A point in the air, `altitude` in meters above sea level.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AirPoint {
    pub at: Planar,
    pub altitude: f64,
}

pub fn ground_route(from: Planar, to: &[Planar]) -> Vec<Step> {
    vec![
        // A group stopped by `ground_stop` would accept a new route and stay put.
        stop_route(false),
        Step::SetTask(surface_mission("Off Road", GROUND_SPEED, from, to)),
    ]
}

/// `Hold` replaces the route, which `StopRoute` alone would only suspend.
pub fn ground_stop() -> Vec<Step> {
    vec![
        Step::SetTask(task("Hold", Node::Table(Vec::new()))),
        stop_route(true),
    ]
}

pub fn ship_route(from: Planar, to: &[Planar]) -> Vec<Step> {
    vec![Step::SetTask(surface_mission(
        "Turning Point",
        SHIP_SPEED,
        from,
        to,
    ))]
}

/// Ships know no `Hold`, so they get a route that asks for no speed.
pub fn ship_stop(at: Planar) -> Vec<Step> {
    vec![Step::SetTask(surface_mission(
        "Turning Point",
        0.0,
        at,
        &[],
    ))]
}

/// Ends in an orbit: DCS sends an aircraft that runs out of route home.
/// Only for a group in flight, which `airborne` tells DCS; one on the ground would
/// need a route that starts with a takeoff.
pub fn air_route(aircraft: Aircraft, from: AirPoint, to: &[AirPoint]) -> Vec<Step> {
    let last = to.len();
    let points = std::iter::once(&from)
        .chain(to)
        .enumerate()
        .map(|(i, point)| {
            let tasks = if i == last {
                vec![orbit(aircraft, *point)]
            } else {
                Vec::new()
            };
            let mut fields = waypoint_fields("Turning Point", aircraft.speed(), point.at, tasks);
            fields.push(("alt", Node::Number(point.altitude)));
            fields.push(("alt_type", Node::Text("BARO")));
            Node::Table(fields)
        })
        .collect();
    vec![Step::SetTask(mission(true, points))]
}

/// Circles around where the aircraft is: a plane cannot stand still.
pub fn air_stop(aircraft: Aircraft, at: AirPoint) -> Vec<Step> {
    vec![Step::SetTask(orbit(aircraft, at))]
}

/// For an aircraft on the ground, which an orbit might make take off.
pub fn parked_stop() -> Vec<Step> {
    vec![Step::ResetTask]
}

fn task(id: &'static str, params: Node) -> Node {
    Node::Table(vec![("id", Node::Text(id)), ("params", params)])
}

fn stop_route(value: bool) -> Step {
    Step::SetCommand(task(
        "StopRoute",
        Node::Table(vec![("value", Node::Bool(value))]),
    ))
}

fn orbit(aircraft: Aircraft, point: AirPoint) -> Node {
    task(
        "Orbit",
        Node::Table(vec![
            ("pattern", Node::Text("Circle")),
            ("point", vec2(point.at)),
            ("speed", Node::Number(aircraft.speed())),
            ("altitude", Node::Number(point.altitude)),
        ]),
    )
}

fn vec2(at: Planar) -> Node {
    Node::Table(vec2_fields(at))
}

/// The one place where the contract's axes become those of a DCS Vec2, whose
/// `x` points north and whose `y` points east.
fn vec2_fields(at: Planar) -> Vec<(&'static str, Node)> {
    vec![("x", Node::Number(at.north)), ("y", Node::Number(at.east))]
}

fn mission(airborne: bool, points: Vec<Node>) -> Node {
    task(
        "Mission",
        Node::Table(vec![
            ("airborne", Node::Bool(airborne)),
            ("route", Node::Table(vec![("points", Node::List(points))])),
        ]),
    )
}

fn surface_mission(action: &'static str, speed: f64, from: Planar, to: &[Planar]) -> Node {
    let points = std::iter::once(&from)
        .chain(to)
        .map(|&at| Node::Table(waypoint_fields(action, speed, at, Vec::new())))
        .collect();
    mission(false, points)
}

fn waypoint_fields(
    action: &'static str,
    speed: f64,
    at: Planar,
    tasks: Vec<Node>,
) -> Vec<(&'static str, Node)> {
    let mut fields = vec2_fields(at);
    fields.extend([
        ("type", Node::Text("Turning Point")),
        ("action", Node::Text(action)),
        ("speed", Node::Number(speed)),
        ("speed_locked", Node::Bool(true)),
        ("ETA", Node::Number(0.0)),
        ("ETA_locked", Node::Bool(false)),
        ("name", Node::Text("")),
        (
            "task",
            task("ComboTask", Node::Table(vec![("tasks", Node::List(tasks))])),
        ),
    ]);
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: Planar = Planar {
        east: 1.0,
        north: 2.0,
    };
    const THERE: Planar = Planar {
        east: -30.0,
        north: 40.0,
    };

    /// Follows field names and, for lists, indices starting at 0.
    fn get<'a>(node: &'a Node, path: &str) -> Option<&'a Node> {
        path.split('.').try_fold(node, |node, key| match node {
            Node::Table(fields) => fields.iter().find(|(name, _)| *name == key).map(|(_, v)| v),
            Node::List(items) => items.get(key.parse::<usize>().ok()?),
            _ => None,
        })
    }

    fn number(node: &Node, path: &str) -> f64 {
        match get(node, path) {
            Some(Node::Number(value)) => *value,
            other => panic!("{path} is {other:?}"),
        }
    }

    fn text(node: &Node, path: &str) -> &'static str {
        match get(node, path) {
            Some(Node::Text(value)) => value,
            other => panic!("{path} is {other:?}"),
        }
    }

    fn only_task(steps: &[Step]) -> &Node {
        match steps {
            [Step::SetTask(task)] => task,
            other => panic!("expected one task, got {other:?}"),
        }
    }

    #[test]
    fn a_ground_route_releases_the_group_before_it_sends_it_off() {
        let steps = ground_route(HERE, &[THERE]);
        let [Step::SetCommand(release), Step::SetTask(mission)] = steps.as_slice() else {
            panic!("{steps:?}");
        };
        assert_eq!(text(release, "id"), "StopRoute");
        assert_eq!(get(release, "params.value"), Some(&Node::Bool(false)));
        assert_eq!(text(mission, "id"), "Mission");
        assert_eq!(get(mission, "params.airborne"), Some(&Node::Bool(false)));
        assert_eq!(text(mission, "params.route.points.0.action"), "Off Road");
        // x is north and y is east.
        assert_eq!(number(mission, "params.route.points.0.x"), 2.0);
        assert_eq!(number(mission, "params.route.points.0.y"), 1.0);
        assert_eq!(number(mission, "params.route.points.1.x"), 40.0);
        assert_eq!(number(mission, "params.route.points.1.y"), -30.0);
        assert_eq!(get(mission, "params.route.points.2"), None);
        assert_eq!(get(mission, "params.route.points.1.alt"), None);
    }

    #[test]
    fn a_ground_stop_drops_the_route_and_halts() {
        let steps = ground_stop();
        let [Step::SetTask(hold), Step::SetCommand(stop)] = steps.as_slice() else {
            panic!("{steps:?}");
        };
        assert_eq!(text(hold, "id"), "Hold");
        assert_eq!(get(stop, "params.value"), Some(&Node::Bool(true)));
    }

    #[test]
    fn an_air_route_has_altitudes_and_ends_in_an_orbit() {
        let from = AirPoint {
            at: HERE,
            altitude: 500.0,
        };
        let to = AirPoint {
            at: THERE,
            altitude: 700.0,
        };
        for (aircraft, speed) in [
            (Aircraft::Plane, PLANE_SPEED),
            (Aircraft::Helicopter, HELICOPTER_SPEED),
        ] {
            let steps = air_route(aircraft, from, &[to]);
            let mission = only_task(&steps);
            assert_eq!(get(mission, "params.airborne"), Some(&Node::Bool(true)));
            let points = "params.route.points";
            assert_eq!(number(mission, &format!("{points}.0.alt")), 500.0);
            assert_eq!(number(mission, &format!("{points}.1.alt")), 700.0);
            assert_eq!(text(mission, &format!("{points}.1.alt_type")), "BARO");
            assert_eq!(number(mission, &format!("{points}.1.speed")), speed);
            assert_eq!(
                get(mission, &format!("{points}.0.task.params.tasks.0")),
                None
            );
            let orbit = format!("{points}.1.task.params.tasks.0");
            assert_eq!(text(mission, &format!("{orbit}.id")), "Orbit");
            assert_eq!(text(mission, &format!("{orbit}.params.pattern")), "Circle");
            assert_eq!(number(mission, &format!("{orbit}.params.point.x")), 40.0);
            assert_eq!(number(mission, &format!("{orbit}.params.altitude")), 700.0);
        }
    }

    #[test]
    fn stopping_an_aircraft_makes_it_circle_where_it_is() {
        let steps = air_stop(
            Aircraft::Plane,
            AirPoint {
                at: HERE,
                altitude: 500.0,
            },
        );
        let orbit = only_task(&steps);
        assert_eq!(text(orbit, "id"), "Orbit");
        assert_eq!(number(orbit, "params.point.y"), 1.0);
    }

    #[test]
    fn ships_sail_a_route_and_stop_by_one_without_speed() {
        let sail = ship_route(HERE, &[THERE]);
        assert_eq!(
            number(only_task(&sail), "params.route.points.1.speed"),
            SHIP_SPEED
        );
        let stop = ship_stop(HERE);
        assert_eq!(number(only_task(&stop), "params.route.points.0.speed"), 0.0);
        assert_eq!(get(only_task(&stop), "params.route.points.1"), None);
    }

    #[test]
    fn steps_name_the_controller_method() {
        let methods: Vec<_> = ground_stop().iter().map(|step| step.call().0).collect();
        assert_eq!(methods, ["setTask", "setCommand"]);
        assert_eq!(parked_stop()[0].call(), ("resetTask", None));
    }
}
