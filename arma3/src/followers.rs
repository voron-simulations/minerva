//! Decides which vehicles of a group on a route get a nudge ("kick") because
//! they stand still far behind their leader. Only the decision: which vehicles
//! are asked about, and what an order to them looks like, needs the game, see
//! `fnc_updateRouteWatches.sqf`.
//!
//! Nothing is remembered here. The addon keeps each vehicle's [`Follower`] and
//! hands it back at the next step, so dropping a group's watch in SQF is all it
//! takes to end it, with no second copy to go stale.

use arma_rs::Value;

/// A point in the map plane.
pub type Point = (f64, f64);

/// How far a vehicle has to get from where it was to count as moving. Above
/// what a vehicle that rocks or turns on the spot covers.
const MOVED_METERS: f64 = 5.0;

/// How long a vehicle has to stand still to count as stalled. Followers also
/// halt for a while when they wait for each other.
const STALLED_SECONDS: f64 = 45.0;

/// A vehicle this close to its leader is where it belongs, moving or not: one
/// parked in formation next to a halted leader must be left alone.
const REJOINED_METERS: f64 = 75.0;

/// A kick ends when the vehicle got this far, or after this long if it did not.
const UNDER_WAY_METERS: f64 = 20.0;
const KICK_SECONDS: f64 = 20.0;

/// Shortest time between two kicks of one vehicle.
const KICK_INTERVAL_SECONDS: f64 = 60.0;

/// How far a kick sends a vehicle. Orders over 42 to 56 m were seen to get
/// vehicles going, and it is more than [`UNDER_WAY_METERS`].
const KICK_METERS: f64 = 50.0;

/// Which way a kick sends a vehicle, one for each kick in the same place: in a
/// live run no vehicle that the first kick had left there got away by being
/// sent the same way again, as if something stood in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Toward,
    /// Lets a vehicle with its nose against something reverse out.
    Back,
    Left,
    Right,
    /// Towards the leader once more, but past what is in between.
    Far,
}

impl Direction {
    /// The order they are tried in. A vehicle that all of them left in the same
    /// place is given up, so this is also how many kicks it gets.
    pub const SEQUENCE: [Self; 5] = [Self::Toward, Self::Back, Self::Left, Self::Right, Self::Far];

    /// Which kick in a row this is, from 1.
    fn number(self) -> u32 {
        self as u32 + 1
    }

    fn from_number(number: f64) -> Option<Self> {
        Self::SEQUENCE
            .into_iter()
            .find(|direction| f64::from(direction.number()) == number)
    }

    fn next(self) -> Option<Self> {
        Self::from_number(f64::from(self.number() + 1))
    }

    /// To add to the compass bearing of the leader, so clockwise.
    fn bearing_offset_degrees(self) -> f64 {
        match self {
            Self::Toward | Self::Far => 0.0,
            Self::Back => 180.0,
            Self::Left => -90.0,
            Self::Right => 90.0,
        }
    }

    fn distance_meters(self) -> f64 {
        match self {
            Self::Far => 2.0 * KICK_METERS,
            _ => KICK_METERS,
        }
    }

    /// What the addon logs, and the label in metrics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Toward => "toward",
            Self::Back => "back",
            Self::Left => "left",
            Self::Right => "right",
            Self::Far => "far",
        }
    }

    /// The ways to try for this kick, because only the addon knows where there
    /// is water: this one, then those of the kicks after it that also lead away
    /// from the leader. If none will do, the addon sends the vehicle to the
    /// leader's own position, as it does at once for a kick towards the leader.
    fn candidates(self) -> impl Iterator<Item = Self> {
        let is_away = |direction: &Self| direction.bearing_offset_degrees() != 0.0;
        let others = Self::SEQUENCE
            .into_iter()
            .skip(self.number() as usize)
            .filter(move |other| is_away(&self) && is_away(other));
        std::iter::once(self).chain(others)
    }

    /// `[word, bearing offset, distance]`
    fn to_value(self) -> Value {
        Value::Array(vec![
            Value::String(self.as_str().to_string()),
            Value::Number(self.bearing_offset_degrees()),
            Value::Number(self.distance_meters()),
        ])
    }
}

/// The latest kick a vehicle got.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Kick {
    /// Where the vehicle was then.
    from: Point,
    seconds_ago: f64,
    /// Also tells which one in a row it was without the vehicle getting away
    /// from there.
    direction: Direction,
}

/// Where a vehicle is in the cycle of being watched and kicked.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Follower {
    /// Under the orders of its formation.
    Watching {
        /// Where it was when it last moved, or was last near its leader.
        still_at: Point,
        still_seconds: f64,
        last_kick: Option<Kick>,
    },
    /// Under an order of its own, to be handed back to the formation.
    Kicked(Kick),
    /// Kicked in vain too often. Stays so until the group gets a new route.
    GivenUp,
}

/// What the addon has to do for a vehicle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    None,
    Kick { direction: Direction },
    HandBack { number: u32, moved_meters: f64 },
    GiveUp { number: u32, moved_meters: f64 },
}

impl Follower {
    /// A vehicle that has not been looked at before.
    fn new(position: Point) -> Self {
        Self::Watching {
            still_at: position,
            still_seconds: 0.0,
            last_kick: None,
        }
    }

    /// The vehicle's next state, `elapsed` seconds after the last one.
    fn step(self, elapsed: f64, position: Point, leader: Point) -> (Self, Action) {
        match self {
            Self::Watching {
                still_at,
                still_seconds,
                last_kick,
            } => {
                let last_kick = last_kick.map(|kick| kick.aged(elapsed));
                // Time spent near the leader does not count: it would get a
                // parked vehicle kicked the moment the leader drives off.
                if has_rejoined(position, leader) || distance(still_at, position) >= MOVED_METERS {
                    let watching = Self::Watching {
                        still_at: position,
                        still_seconds: 0.0,
                        last_kick,
                    };
                    return (watching, Action::None);
                }
                let still_seconds = still_seconds + elapsed;
                let too_soon =
                    last_kick.is_some_and(|kick| kick.seconds_ago < KICK_INTERVAL_SECONDS);
                if still_seconds < STALLED_SECONDS || too_soon {
                    let watching = Self::Watching {
                        still_at,
                        still_seconds,
                        last_kick,
                    };
                    return (watching, Action::None);
                }
                Self::kick_or_give_up(position, last_kick)
            }
            Self::Kicked(kick) => {
                let kick = kick.aged(elapsed);
                let moved_meters = distance(kick.from, position);
                if moved_meters < UNDER_WAY_METERS && kick.seconds_ago < KICK_SECONDS {
                    return (Self::Kicked(kick), Action::None);
                }
                let watching = Self::Watching {
                    still_at: position,
                    still_seconds: 0.0,
                    last_kick: Some(kick),
                };
                let number = kick.direction.number();
                (
                    watching,
                    Action::HandBack {
                        number,
                        moved_meters,
                    },
                )
            }
            Self::GivenUp => (self, Action::None),
        }
    }

    fn kick_or_give_up(position: Point, last_kick: Option<Kick>) -> (Self, Action) {
        // Judged by where the vehicle stalls again, not by whether the kick got
        // it moving: one that drives back to the same place each time would
        // otherwise be kicked for ever.
        let in_vain = last_kick
            .map(|kick| (kick.direction, distance(kick.from, position)))
            .filter(|&(_, moved_meters)| moved_meters < UNDER_WAY_METERS);
        let direction = match in_vain {
            None => Direction::Toward,
            Some((last, moved_meters)) => match last.next() {
                Some(next) => next,
                None => {
                    let number = last.number();
                    let give_up = Action::GiveUp {
                        number,
                        moved_meters,
                    };
                    return (Self::GivenUp, give_up);
                }
            },
        };
        let kick = Kick {
            from: position,
            seconds_ago: 0.0,
            direction,
        };
        (Self::Kicked(kick), Action::Kick { direction })
    }

    /// Whether this vehicle needs no more watching once the route is done.
    fn is_settled(self, position: Point, leader: Point) -> bool {
        match self {
            Self::Watching { .. } => has_rejoined(position, leader),
            // It still has to be handed back.
            Self::Kicked(_) => false,
            Self::GivenUp => true,
        }
    }
}

impl Kick {
    fn aged(self, elapsed: f64) -> Self {
        Self {
            seconds_ago: self.seconds_ago + elapsed,
            ..self
        }
    }
}

/// Steps every follower of a group. Each is given as its position and the
/// memory the last step returned for it, or `[]` if there was none; see
/// [`Follower::to_value`] for the form.
///
/// `decided` is told every action, in the order of the followers.
///
/// Returns whether the group's watch is over, and `[action, number, moved
/// meters, ways, memory]` for each follower in the same order. The ways are
/// empty but for a kick, which goes the first that the terrain allows, see
/// [`Direction::candidates`] and [`Direction::to_value`]. The watch outlives the
/// route, because the leader completes it alone while its followers may be far
/// behind: it ends when the route is done and each follower is near the leader
/// or was given up.
pub fn step_group(
    elapsed: f64,
    is_route_done: bool,
    leader: Point,
    followers: Vec<(Point, Value)>,
    mut decided: impl FnMut(Action),
) -> Result<(bool, Value), String> {
    let mut is_over = is_route_done;
    let mut answers = Vec::with_capacity(followers.len());
    for (position, memory) in followers {
        let follower = match &memory {
            Value::Array(parts) if parts.is_empty() => Follower::new(position),
            _ => Follower::from_value(&memory)
                .ok_or_else(|| format!("malformed follower memory: {memory}"))?,
        };
        let (next, action) = follower.step(elapsed, position, leader);
        is_over = is_over && next.is_settled(position, leader);
        decided(action);
        answers.push(answer(action, next));
    }
    Ok((is_over, Value::Array(answers)))
}

fn answer(action: Action, next: Follower) -> Value {
    let (word, number, moved_meters, ways) = match action {
        Action::None => ("none", 0, 0.0, Vec::new()),
        Action::Kick { direction } => (
            "kick",
            direction.number(),
            0.0,
            direction.candidates().map(Direction::to_value).collect(),
        ),
        Action::HandBack {
            number,
            moved_meters,
        } => ("hand_back", number, moved_meters, Vec::new()),
        Action::GiveUp {
            number,
            moved_meters,
        } => ("give_up", number, moved_meters, Vec::new()),
    };
    Value::Array(vec![
        Value::String(word.to_string()),
        Value::Number(f64::from(number)),
        rounded(moved_meters),
        Value::Array(ways),
        next.to_value(),
    ])
}

impl Follower {
    /// The form in which the addon keeps it, without looking inside:
    /// `["watching", still_at, still_seconds, [] or kick]`, `["kicked", kick]`
    /// or `["given_up"]`, where a kick is `[from, seconds_ago, number]`.
    fn to_value(self) -> Value {
        let word = |word: &str| Value::String(word.to_string());
        Value::Array(match self {
            Self::Watching {
                still_at,
                still_seconds,
                last_kick,
            } => vec![
                word("watching"),
                point_to_value(still_at),
                rounded(still_seconds),
                last_kick.map_or_else(|| Value::Array(Vec::new()), Kick::to_value),
            ],
            Self::Kicked(kick) => vec![word("kicked"), kick.to_value()],
            Self::GivenUp => vec![word("given_up")],
        })
    }

    fn from_value(value: &Value) -> Option<Self> {
        let Value::Array(parts) = value else {
            return None;
        };
        let (Value::String(word), rest) = parts.split_first()? else {
            return None;
        };
        match (word.as_str(), rest) {
            ("watching", [still_at, Value::Number(still_seconds), last_kick]) => {
                Some(Self::Watching {
                    still_at: point_from_value(still_at)?,
                    still_seconds: *still_seconds,
                    last_kick: match last_kick {
                        Value::Array(parts) if parts.is_empty() => None,
                        kick => Some(Kick::from_value(kick)?),
                    },
                })
            }
            ("kicked", [kick]) => Some(Self::Kicked(Kick::from_value(kick)?)),
            ("given_up", []) => Some(Self::GivenUp),
            _ => None,
        }
    }
}

impl Kick {
    fn to_value(self) -> Value {
        Value::Array(vec![
            point_to_value(self.from),
            rounded(self.seconds_ago),
            Value::Number(f64::from(self.direction.number())),
        ])
    }

    fn from_value(value: &Value) -> Option<Self> {
        let Value::Array(parts) = value else {
            return None;
        };
        let [from, Value::Number(seconds_ago), Value::Number(number)] = parts.as_slice() else {
            return None;
        };
        Some(Self {
            from: point_from_value(from)?,
            seconds_ago: *seconds_ago,
            direction: Direction::from_number(*number)?,
        })
    }
}

fn point_to_value(point: Point) -> Value {
    Value::Array(vec![rounded(point.0), rounded(point.1)])
}

fn point_from_value(value: &Value) -> Option<Point> {
    let Value::Array(parts) = value else {
        return None;
    };
    match parts.as_slice() {
        [Value::Number(x), Value::Number(y)] => Some((*x, *y)),
        _ => None,
    }
}

/// To a tenth. SQF keeps no more at map coordinates, and it keeps the answer
/// short, which has to fit in Arma's 10 kB buffer.
fn rounded(number: f64) -> Value {
    Value::Number((number * 10.0).round() / 10.0)
}

fn has_rejoined(position: Point, leader: Point) -> bool {
    distance(position, leader) <= REJOINED_METERS
}

fn distance(from: Point, to: Point) -> f64 {
    (to.0 - from.0).hypot(to.1 - from.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: f64 = 5.0;
    const START: Point = (1000.0, 1000.0);
    const FAR_LEADER: Point = (1500.0, 1000.0);

    fn east(meters: f64) -> Point {
        (START.0 + meters, START.1)
    }

    /// Steps a vehicle and collects what happened, as (seconds, action).
    struct Run {
        follower: Follower,
        seconds: f64,
        actions: Vec<(f64, Action)>,
    }

    impl Run {
        fn new() -> Self {
            Self {
                follower: Follower::new(START),
                seconds: 0.0,
                actions: Vec::new(),
            }
        }

        fn stay(&mut self, seconds: f64, position: Point, leader: Point) -> &mut Self {
            let until = self.seconds + seconds;
            while self.seconds < until {
                self.seconds += STEP;
                let (next, action) = self.follower.step(STEP, position, leader);
                self.follower = next;
                if action != Action::None {
                    self.actions.push((self.seconds, action));
                }
            }
            self
        }

        fn kicks(&self) -> Vec<(f64, u32)> {
            self.actions
                .iter()
                .filter_map(|&(at, action)| match action {
                    Action::Kick { direction } => Some((at, direction.number())),
                    _ => None,
                })
                .collect()
        }
    }

    #[test]
    fn a_vehicle_standing_still_far_behind_is_kicked_after_45_seconds() {
        let mut run = Run::new();
        run.stay(40.0, START, FAR_LEADER);
        assert_eq!(run.actions, vec![]);
        run.stay(5.0, START, FAR_LEADER);
        let direction = Direction::Toward;
        assert_eq!(run.actions, vec![(45.0, Action::Kick { direction })]);
    }

    #[test]
    fn a_vehicle_near_its_leader_is_never_kicked() {
        for gap in [0.0, 30.0, 75.0] {
            let mut run = Run::new();
            run.stay(3600.0, START, east(gap));
            assert_eq!(run.actions, vec![], "{gap}");
        }
        let mut run = Run::new();
        run.stay(45.0, START, east(75.1));
        assert_eq!(run.kicks(), vec![(45.0, 1)]);
    }

    #[test]
    fn time_parked_near_the_leader_does_not_count_once_the_leader_drives_off() {
        let mut run = Run::new();
        run.stay(600.0, START, east(50.0));
        run.stay(40.0, START, FAR_LEADER);
        assert_eq!(run.actions, vec![]);
        run.stay(5.0, START, FAR_LEADER);
        assert_eq!(run.kicks(), vec![(645.0, 1)]);
    }

    #[test]
    fn a_moving_vehicle_is_not_kicked_however_far_behind() {
        let mut run = Run::new();
        for step in 1..200 {
            // 1 m/s, far slower than any vehicle that drives.
            run.stay(STEP, east(-5.0 * f64::from(step)), FAR_LEADER);
        }
        assert_eq!(run.actions, vec![]);
    }

    #[test]
    fn rocking_on_the_spot_is_standing_still() {
        let mut run = Run::new();
        for step in 0..9 {
            run.stay(STEP, east(f64::from(step % 2) * 4.9), FAR_LEADER);
        }
        assert_eq!(run.kicks(), vec![(45.0, 1)]);
    }

    #[test]
    fn a_kicked_vehicle_is_handed_back_once_it_is_under_way() {
        let mut run = Run::new();
        run.stay(45.0, START, FAR_LEADER);
        run.stay(5.0, east(19.9), FAR_LEADER);
        assert_eq!(run.actions.len(), 1);
        run.stay(5.0, east(20.0), FAR_LEADER);
        let hand_back = Action::HandBack {
            number: 1,
            moved_meters: 20.0,
        };
        assert_eq!(run.actions[1..], [(55.0, hand_back)]);
    }

    #[test]
    fn a_kicked_vehicle_that_does_not_move_is_handed_back_after_20_seconds() {
        let mut run = Run::new();
        run.stay(65.0, START, FAR_LEADER);
        let hand_back = Action::HandBack {
            number: 1,
            moved_meters: 0.0,
        };
        assert_eq!(run.actions[1..], [(65.0, hand_back)]);
    }

    #[test]
    fn a_kicked_vehicle_is_handed_back_even_next_to_its_leader() {
        let mut run = Run::new();
        run.stay(45.0, START, FAR_LEADER);
        run.stay(20.0, START, east(10.0));
        assert!(matches!(run.actions[1], (65.0, Action::HandBack { .. })));
    }

    #[test]
    fn kicks_are_at_least_a_minute_apart() {
        // Handed back at once and stalled again: still for 45 s after 50 s.
        let mut run = Run::new();
        run.stay(45.0, START, FAR_LEADER);
        run.stay(200.0, east(30.0), FAR_LEADER);
        let kicks = run.kicks();
        assert_eq!(kicks[..2], [(45.0, 1), (105.0, 1)]);

        // Rejoining in between does not make it sooner.
        let mut run = Run::new();
        run.stay(45.0, START, FAR_LEADER);
        run.stay(5.0, east(30.0), east(40.0));
        run.stay(200.0, east(30.0), FAR_LEADER);
        assert_eq!(run.kicks()[1].0, 105.0);
    }

    #[test]
    fn a_vehicle_that_five_kicks_do_not_move_is_given_up_once() {
        let mut run = Run::new();
        run.stay(3600.0, START, FAR_LEADER);
        let numbers: Vec<u32> = run.kicks().iter().map(|&(_, number)| number).collect();
        assert_eq!(numbers, vec![1, 2, 3, 4, 5]);
        let give_ups: Vec<_> = run
            .actions
            .iter()
            .filter(|(_, action)| matches!(action, Action::GiveUp { .. }))
            .collect();
        assert_eq!(give_ups.len(), 1);
        assert_eq!(run.follower, Follower::GivenUp);
        // Each kick was handed back before the next, the last one too.
        assert_eq!(run.actions.len(), 5 + 5 + 1);
    }

    #[test]
    fn a_vehicle_that_keeps_coming_back_to_its_place_is_given_up() {
        // Parked in a formation slot that is far from the leader: the kick
        // works, and then the vehicle returns.
        let mut run = Run::new();
        for _ in 0..10 {
            while !matches!(run.follower, Follower::Kicked(_) | Follower::GivenUp) {
                run.stay(STEP, START, FAR_LEADER);
            }
            run.stay(STEP, east(50.0), FAR_LEADER);
        }
        assert_eq!(run.kicks().len(), 5);
        assert_eq!(run.follower, Follower::GivenUp);
    }

    #[test]
    fn the_count_starts_over_where_a_kick_got_the_vehicle_somewhere() {
        let mut run = Run::new();
        run.stay(4.0 * 65.0, START, FAR_LEADER);
        assert_eq!(run.kicks().len(), 4);
        run.stay(100.0, east(60.0), FAR_LEADER);
        assert_eq!(run.kicks()[4].1, 1);
    }

    #[test]
    fn each_kick_in_the_same_place_goes_another_way() {
        let mut run = Run::new();
        run.stay(3600.0, START, FAR_LEADER);
        let orders: Vec<_> = run
            .actions
            .iter()
            .filter_map(|&(_, action)| match action {
                Action::Kick { direction } => Some((
                    direction.number(),
                    direction.as_str(),
                    direction.bearing_offset_degrees(),
                    direction.distance_meters(),
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            orders,
            vec![
                (1, "toward", 0.0, 50.0),
                (2, "back", 180.0, 50.0),
                (3, "left", -90.0, 50.0),
                (4, "right", 90.0, 50.0),
                (5, "far", 0.0, 100.0),
            ]
        );
    }

    #[test]
    fn the_directions_start_over_where_a_kick_got_the_vehicle_somewhere() {
        for direction in Direction::SEQUENCE {
            let last_kick = Some(Kick {
                from: START,
                seconds_ago: 60.0,
                direction,
            });
            let kicked = |position| match Follower::kick_or_give_up(position, last_kick).1 {
                Action::Kick { direction } => Some(direction),
                _ => None,
            };
            assert_eq!(kicked(east(20.0)), Some(Direction::Toward));
            assert_eq!(kicked(east(19.9)), direction.next());
        }
    }

    #[test]
    fn only_a_kick_away_from_the_leader_can_go_another_way_instead() {
        use Direction::*;
        for (direction, candidates) in [
            (Toward, vec![Toward]),
            (Back, vec![Back, Left, Right]),
            (Left, vec![Left, Right]),
            (Right, vec![Right]),
            (Far, vec![Far]),
        ] {
            assert_eq!(direction.candidates().collect::<Vec<_>>(), candidates);
        }
    }

    #[test]
    fn a_vehicle_given_up_stays_so() {
        for (position, leader) in [
            (START, FAR_LEADER),
            (east(300.0), FAR_LEADER),
            (START, START),
        ] {
            assert_eq!(
                Follower::GivenUp.step(STEP, position, leader),
                (Follower::GivenUp, Action::None)
            );
        }
    }

    /// One follower per item; returns whether the watch is over.
    fn watch_is_over(is_route_done: bool, followers: &[(Point, Follower)]) -> bool {
        let followers = followers
            .iter()
            .map(|&(position, follower)| (position, follower.to_value()))
            .collect();
        match step_group(STEP, is_route_done, FAR_LEADER, followers, |_| {}) {
            Ok((is_over, _)) => is_over,
            Err(err) => panic!("{err}"),
        }
    }

    #[test]
    fn a_watch_ends_once_the_route_is_done_and_everyone_is_accounted_for() {
        let near = (FAR_LEADER, Follower::new(FAR_LEADER));
        let behind = (START, Follower::new(START));
        let given_up = (START, Follower::GivenUp);
        let kicked = (
            FAR_LEADER,
            Follower::Kicked(Kick {
                from: FAR_LEADER,
                seconds_ago: 0.0,
                direction: Direction::Toward,
            }),
        );
        assert!(watch_is_over(true, &[]));
        assert!(watch_is_over(true, &[near, given_up]));
        // The leader arrived, but not everyone else.
        assert!(!watch_is_over(true, &[near, behind]));
        // It has an order of its own that nobody else would end.
        assert!(!watch_is_over(true, &[near, kicked]));
        // At the start of a route everyone is near.
        assert!(!watch_is_over(false, &[near]));
        assert!(!watch_is_over(false, &[]));
    }

    #[test]
    fn every_state_survives_the_trip_through_the_addon() {
        let kick = Kick {
            from: (12345.6, 0.1),
            seconds_ago: 61.2,
            direction: Direction::Left,
        };
        let watching = |last_kick| Follower::Watching {
            still_at: START,
            still_seconds: 12.3,
            last_kick,
        };
        for follower in [
            watching(None),
            watching(Some(kick)),
            Follower::Kicked(kick),
            Follower::GivenUp,
        ] {
            assert_eq!(Follower::from_value(&follower.to_value()), Some(follower));
        }
    }

    #[test]
    fn a_malformed_memory_is_an_error() {
        let word = |word: &str| Value::String(word.to_string());
        let number = Value::Number(1.0);
        let point = point_to_value(START);
        let kick = |from: &Value| Value::Array(vec![from.clone(), number.clone(), number.clone()]);
        let numbered = |kick_number| {
            Value::Array(vec![
                point.clone(),
                number.clone(),
                Value::Number(kick_number),
            ])
        };
        for memory in [
            Value::Null,
            Value::Array(vec![number.clone()]),
            Value::Array(vec![word("asleep")]),
            Value::Array(vec![word("kicked")]),
            Value::Array(vec![word("kicked"), Value::Null]),
            Value::Array(vec![word("kicked"), Value::Array(vec![point.clone()])]),
            Value::Array(vec![word("kicked"), kick(&Value::Null)]),
            Value::Array(vec![word("kicked"), kick(&Value::Array(vec![]))]),
            Value::Array(vec![word("kicked"), numbered(0.0)]),
            Value::Array(vec![word("kicked"), numbered(1.5)]),
            Value::Array(vec![word("kicked"), numbered(6.0)]),
        ] {
            let text = memory.to_string();
            let result = step_group(STEP, false, FAR_LEADER, vec![(START, memory)], |_| {});
            assert!(result.is_err(), "{text}");
        }
    }
}
