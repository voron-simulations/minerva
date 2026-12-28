//! Follows a group along the route it was given. DCS does not tell scripts which
//! waypoint a group is heading for, so it is inferred from where the group is.

use crate::model::Planar;
use crate::queue::RouteOrder;

/// A waypoint of an accepted route.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Waypoint {
    pub at: Planar,
    pub altitude: f64,
}

/// What an observed position means for the route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Underway,
    /// The group reached the end of a looped route, which therefore has to be
    /// given to it again.
    LapDone,
    /// The group reached the end of its last order.
    Arrived,
}

/// The route a group was last given and how far along it the group is.
#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    order: RouteOrder,
    waypoints: Vec<Waypoint>,
    /// Index of the waypoint the group is heading for. May equal the length:
    /// all reached.
    next: usize,
    /// How close counts as having reached a waypoint.
    radius: f64,
    /// Where the current leg started, and whether the group has left there.
    leg_start: Planar,
    departed: bool,
    /// Mission time at which the group was given the route.
    ordered_at: f64,
}

impl Route {
    pub fn new(
        order: RouteOrder,
        waypoints: Vec<Waypoint>,
        start: Planar,
        radius: f64,
        ordered_at: f64,
    ) -> Self {
        Self {
            order,
            waypoints,
            next: 0,
            radius,
            leg_start: start,
            departed: false,
            ordered_at,
        }
    }

    pub fn ordered_at(&self) -> f64 {
        self.ordered_at
    }

    pub fn order(&self) -> &RouteOrder {
        &self.order
    }

    /// The waypoints not yet reached.
    pub fn remaining(&self) -> &[Waypoint] {
        self.waypoints.get(self.next..).unwrap_or_default()
    }

    /// Takes note of where the group is now.
    ///
    /// A group cuts corners and is only looked at about once a second, so a
    /// waypoint may never be seen as reached. Reaching any later one then counts
    /// for those before it, or a missed waypoint would end a looped patrol. That
    /// is only sound once the group has left the start of its leg: on a route
    /// A-B-A, a group still at the first A has not reached the last one.
    pub fn observe(&mut self, at: Planar) -> Progress {
        self.departed |= at.distance(self.leg_start) > self.radius;
        let ahead = if self.departed { usize::MAX } else { 1 };
        let reached = self
            .remaining()
            .iter()
            .take(ahead)
            .position(|waypoint| at.distance(waypoint.at) <= self.radius);
        if let Some(skipped) = reached {
            self.next += skipped + 1;
            self.leg_start = at;
            self.departed = false;
        }
        if !self.remaining().is_empty() {
            Progress::Underway
        } else if self.repeats() {
            self.next = 0;
            Progress::LapDone
        } else {
            Progress::Arrived
        }
    }

    /// A loop over a single waypoint is not one: the group is there already.
    fn repeats(&self) -> bool {
        self.order.looped && self.waypoints.len() > 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RADIUS: f64 = 10.0;

    fn at(east: f64) -> Planar {
        Planar { east, north: 0.0 }
    }

    fn route(waypoints: &[f64], looped: bool, start: f64) -> Route {
        Route::new(
            RouteOrder {
                targets: Vec::new(),
                looped,
            },
            waypoints
                .iter()
                .map(|&east| Waypoint {
                    at: at(east),
                    altitude: 0.0,
                })
                .collect(),
            at(start),
            RADIUS,
            0.0,
        )
    }

    #[test]
    fn drops_waypoints_as_they_are_reached() {
        let mut route = route(&[100.0, 200.0], false, 0.0);
        assert_eq!(route.observe(at(50.0)), Progress::Underway);
        assert_eq!(route.remaining().len(), 2);
        assert_eq!(route.observe(at(95.0)), Progress::Underway);
        assert_eq!(route.remaining().len(), 1);
        assert_eq!(route.observe(at(200.0)), Progress::Arrived);
        assert!(route.remaining().is_empty());
    }

    #[test]
    fn a_missed_waypoint_does_not_stop_a_loop() {
        let mut route = route(&[100.0, 200.0, 300.0], true, 0.0);
        assert_eq!(route.observe(at(150.0)), Progress::Underway);
        assert_eq!(route.observe(at(300.0)), Progress::LapDone);
        assert_eq!(route.remaining().len(), 3);
    }

    #[test]
    fn a_route_that_returns_to_its_start_is_not_done_at_the_start() {
        let mut route = route(&[0.0, 100.0, 0.0], true, 0.0);
        assert_eq!(route.observe(at(0.0)), Progress::Underway);
        assert_eq!(route.observe(at(0.0)), Progress::Underway);
        assert_eq!(route.remaining().len(), 2);
        assert_eq!(route.observe(at(100.0)), Progress::Underway);
        assert_eq!(route.observe(at(0.0)), Progress::LapDone);
    }

    #[test]
    fn a_route_whose_end_is_where_the_group_starts_is_not_done_at_once() {
        let mut route = route(&[100.0, 0.0], true, 0.0);
        assert_eq!(route.observe(at(5.0)), Progress::Underway);
        assert_eq!(route.remaining().len(), 2);
    }

    #[test]
    fn neighbouring_waypoints_are_reached_one_by_one() {
        let mut route = route(&[100.0, 105.0], false, 0.0);
        assert_eq!(route.observe(at(102.0)), Progress::Underway);
        assert_eq!(route.observe(at(102.0)), Progress::Arrived);
    }

    #[test]
    fn a_loop_over_one_waypoint_ends_there() {
        let mut route = route(&[100.0], true, 0.0);
        assert_eq!(route.observe(at(100.0)), Progress::Arrived);
    }
}
