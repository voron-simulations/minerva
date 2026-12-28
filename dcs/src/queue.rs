//! Orders on their way from the gRPC threads to the simulation thread.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use minerva_server::{Command, CommandId, CommandKind, CommandSink, GroupId, Target};
use parking_lot::Mutex;

/// The kinds [`Order::from_command`] translates. Written out rather than
/// `CommandKind::ALL`, so that a kind added to the contract is not advertised
/// before this adapter can execute it.
pub const SUPPORTED: &[CommandKind] = &[CommandKind::Move, CommandKind::Patrol, CommandKind::Stop];

/// How long before the client is told of a timeout an order stops being
/// available. The contract forbids starting an order after its failure was
/// reported, and handing one over takes a moment.
const DEADLINE_MARGIN: Duration = Duration::from_secs(1);

/// Go to `targets` in turn, again and again if `looped`.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteOrder {
    pub targets: Vec<Target>,
    pub looped: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OrderKind {
    /// Move and Patrol: a move is a route with one target.
    Route(RouteOrder),
    Stop,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Order {
    pub group: GroupId,
    pub kind: OrderKind,
}

impl Order {
    /// `None` for a command of a kind this adapter does not advertise.
    pub fn from_command(command: &Command) -> Option<Self> {
        let kind = match command {
            Command::Move { position, .. } => OrderKind::Route(RouteOrder {
                targets: vec![*position],
                looped: false,
            }),
            Command::Patrol {
                waypoints, loop_, ..
            } => OrderKind::Route(RouteOrder {
                targets: waypoints.clone(),
                looped: *loop_,
            }),
            Command::Stop { .. } => OrderKind::Stop,
            _ => return None,
        };
        Some(Self {
            group: command.group_id().clone(),
            kind,
        })
    }
}

struct Queued {
    id: CommandId,
    order: Order,
    deadline: Instant,
}

/// Filled by the gRPC threads through [`CommandSink`], emptied by the simulation
/// thread, which cannot be called from outside and has to come and ask.
pub struct OrderQueue {
    /// How long an order may wait to be picked up.
    patience: Duration,
    orders: Mutex<VecDeque<Queued>>,
}

impl OrderQueue {
    /// For a dispatcher that gives up on a command after `command_timeout`.
    pub fn new(command_timeout: Duration) -> Self {
        Self {
            patience: command_timeout.saturating_sub(DEADLINE_MARGIN),
            orders: Mutex::default(),
        }
    }

    pub fn push(&self, id: CommandId, order: Order, now: Instant) {
        let mut orders = self.orders.lock();
        // Nobody polls while the simulation is paused, so expired orders have to
        // be cleared out here for the queue to stay bounded.
        drop_expired(&mut orders, now);
        orders.push_back(Queued {
            id,
            order,
            deadline: now + self.patience,
        });
    }

    /// Takes the oldest `max` orders that may still be started.
    pub fn pop(&self, max: usize, now: Instant) -> Vec<(CommandId, Order)> {
        let mut orders = self.orders.lock();
        drop_expired(&mut orders, now);
        let count = orders.len().min(max);
        orders
            .drain(..count)
            .map(|queued| (queued.id, queued.order))
            .collect()
    }

    pub fn clear(&self) {
        self.orders.lock().clear();
    }
}

/// Every order waits equally long, so the expired ones are at the front. They
/// need no answer: the dispatcher reports the timeout by itself.
fn drop_expired(orders: &mut VecDeque<Queued>, now: Instant) {
    while orders.front().is_some_and(|queued| queued.deadline <= now) {
        orders.pop_front();
    }
}

impl CommandSink for OrderQueue {
    fn supported(&self) -> &[CommandKind] {
        SUPPORTED
    }

    fn dispatch(&self, id: CommandId, command: &Command) {
        match Order::from_command(command) {
            Some(order) => self.push(id, order, Instant::now()),
            // The dispatcher only passes on kinds in `SUPPORTED`.
            None => tracing::error!(%id, "minerva: dispatched a command DCS cannot execute"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(5);

    fn stop(group: &str) -> Order {
        Order {
            group: group.into(),
            kind: OrderKind::Stop,
        }
    }

    fn groups(orders: &[(CommandId, Order)]) -> Vec<&str> {
        orders.iter().map(|(_, o)| o.group.as_str()).collect()
    }

    #[test]
    fn hands_out_orders_oldest_first_up_to_the_limit() {
        let queue = OrderQueue::new(TIMEOUT);
        let now = Instant::now();
        for (id, group) in ["a", "b", "c"].into_iter().enumerate() {
            queue.push(CommandId::from(id as u64), stop(group), now);
        }
        assert_eq!(groups(&queue.pop(2, now)), ["a", "b"]);
        assert_eq!(groups(&queue.pop(2, now)), ["c"]);
        assert!(queue.pop(2, now).is_empty());
    }

    #[test]
    fn an_order_expires_a_second_before_the_client_hears_of_a_timeout() {
        let queue = OrderQueue::new(TIMEOUT);
        let start = Instant::now();
        queue.push(CommandId::from(1), stop("early"), start);
        queue.push(
            CommandId::from(2),
            stop("late"),
            start + Duration::from_secs(1),
        );
        let after = start + Duration::from_secs(4);
        assert_eq!(groups(&queue.pop(9, after)), ["late"]);
    }

    #[test]
    fn expired_orders_do_not_pile_up_while_nobody_polls() {
        let queue = OrderQueue::new(TIMEOUT);
        let start = Instant::now();
        for i in 0..100 {
            let now = start + Duration::from_secs(i);
            queue.push(CommandId::from(i), stop("g"), now);
        }
        assert!(queue.orders.lock().len() <= 4);
    }

    #[test]
    fn a_timeout_within_the_margin_leaves_no_time_to_start_anything() {
        let queue = OrderQueue::new(Duration::from_millis(500));
        let now = Instant::now();
        queue.push(CommandId::from(1), stop("g"), now);
        assert!(queue.pop(1, now).is_empty());
    }

    #[test]
    fn translates_exactly_the_kinds_it_advertises() {
        let group_id = GroupId::from("g");
        let Some(position) = Target::new(1.0, 2.0, None) else {
            panic!("finite")
        };
        let commands = [
            Command::Move {
                group_id: group_id.clone(),
                position,
            },
            Command::SearchAndDestroy {
                group_id: group_id.clone(),
                position,
            },
            Command::DefendZone {
                group_id: group_id.clone(),
                position,
            },
            Command::Patrol {
                group_id: group_id.clone(),
                waypoints: vec![position],
                loop_: true,
            },
            Command::Support {
                supporter_group_id: group_id.clone(),
                supported_group_id: "h".into(),
                support_type: "medical".to_string(),
            },
            Command::Stop { group_id },
        ];
        let queue = OrderQueue::new(TIMEOUT);
        for command in &commands {
            let advertised = queue.supported().contains(&command.kind());
            assert_eq!(Order::from_command(command).is_some(), advertised);
            queue.dispatch(CommandId::from(0), command);
        }
        assert_eq!(queue.pop(9, Instant::now()).len(), SUPPORTED.len());
    }
}
