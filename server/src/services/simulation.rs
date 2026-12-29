use std::sync::Arc;

use tokio::sync::{broadcast, mpsc};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

use crate::commands::Dispatcher;
use crate::metrics::{Disconnect, GrpcMetrics, Stream, StreamMessage, Subscriber};
use crate::proto;
use crate::services::ResponseStream;
use crate::state::{SimulationEvent, StateCache};

const SUBSCRIBER_CHANNEL_CAPACITY: usize = 16;

pub struct SimulationServiceImpl {
    state: Arc<StateCache>,
    dispatcher: Arc<Dispatcher>,
    metrics: GrpcMetrics,
}

impl SimulationServiceImpl {
    pub(crate) fn new(
        state: Arc<StateCache>,
        dispatcher: Arc<Dispatcher>,
        metrics: GrpcMetrics,
    ) -> Self {
        Self {
            state,
            dispatcher,
            metrics,
        }
    }
}

#[tonic::async_trait]
impl proto::simulation_service_server::SimulationService for SimulationServiceImpl {
    async fn get_simulation_info(
        &self,
        _request: Request<proto::GetSimulationInfoRequest>,
    ) -> Result<Response<proto::GetSimulationInfoResponse>, Status> {
        let mut info = self
            .state
            .simulation_info()
            .ok_or_else(|| Status::unavailable("simulation info not set"))?;
        // Filled in here from the dispatcher (an adapter has no way to supply
        // it), so the advertised set is exactly the one `Dispatcher::send`
        // enforces.
        info.supported_commands = self
            .dispatcher
            .supported()
            .iter()
            .map(|kind| proto::CommandKind::from(*kind) as i32)
            .collect();
        Ok(Response::new(proto::GetSimulationInfoResponse {
            info: Some(info),
        }))
    }

    type SubscribeSimulationUpdatesStream =
        ResponseStream<proto::SubscribeSimulationUpdatesResponse>;

    async fn subscribe_simulation_updates(
        &self,
        _request: Request<proto::SubscribeSimulationUpdatesRequest>,
    ) -> Result<Response<Self::SubscribeSimulationUpdatesStream>, Status> {
        let (snapshot, snapshot_sequence, updates) = self.state.subscribe_simulation_updates();

        let (tx, rx) = mpsc::channel(SUBSCRIBER_CHANNEL_CAPACITY);
        let subscriber = self.metrics.subscribed(Stream::Simulation);
        tokio::spawn(async move {
            let reason =
                forward_simulation_updates(&subscriber, snapshot, snapshot_sequence, updates, tx)
                    .await;
            subscriber.disconnected(reason);
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }
}

async fn forward_simulation_updates(
    subscriber: &Subscriber,
    snapshot: Option<proto::SimulationStateUpdate>,
    snapshot_sequence: u64,
    mut updates: broadcast::Receiver<SimulationEvent>,
    tx: mpsc::Sender<Result<proto::SubscribeSimulationUpdatesResponse, Status>>,
) -> Disconnect {
    if let Some(state) = snapshot {
        let response = proto::SubscribeSimulationUpdatesResponse { state: Some(state) };
        if tx.send(Ok(response)).await.is_err() {
            return Disconnect::ClientGone;
        }
        subscriber.sent(StreamMessage::SimulationSnapshot);
    }

    loop {
        // Without racing `tx.closed()` here, a disconnected client's task
        // (and its broadcast::Receiver) would linger until the next
        // simulation update happened to occur.
        tokio::select! {
            () = tx.closed() => return Disconnect::ClientGone,
            update = updates.recv() => match update {
                Ok(event) => {
                    // Already reflected in (or older than) the snapshot
                    // above -- see the matching comment in
                    // services/group.rs's forward_group_updates.
                    if event.sequence <= snapshot_sequence {
                        continue;
                    }
                    if tx.send(Ok(event.response)).await.is_err() {
                        return Disconnect::ClientGone;
                    }
                    subscriber.sent(StreamMessage::SimulationState);
                }
                // See services/group.rs's forward_group_updates: a lagged
                // subscriber is aborted, not silently resynced.
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    subscriber.dropped(missed);
                    let _ = tx
                        .send(Err(Status::aborted("subscriber lagged; resubscribe")))
                        .await;
                    return Disconnect::Lagged;
                }
                Err(broadcast::error::RecvError::Closed) => return Disconnect::ServerStopped,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::value_of;

    /// See services/group.rs's matching test: driven directly against an
    /// already-lagged receiver so it doesn't depend on network backpressure.
    #[tokio::test]
    async fn aborts_a_lagged_subscriber() {
        let cache = StateCache::new();
        let (_, _, updates) = cache.subscribe_simulation_updates();
        for i in 0..300 {
            cache.set_simulation_state(proto::SimulationStateUpdate {
                simulation_time: i,
                ..Default::default()
            });
        }

        let (tx, mut rx) = mpsc::channel(1);
        let metrics = GrpcMetrics::default();
        let subscriber = metrics.subscribed(Stream::Simulation);
        let reason = forward_simulation_updates(&subscriber, None, 0, updates, tx).await;

        let status = match rx.recv().await {
            Some(Err(status)) => status,
            other => panic!("expected an aborted response, got {other:?}"),
        };
        assert_eq!(status.code(), tonic::Code::Aborted);
        assert_eq!(reason, Disconnect::Lagged);
        let dropped = value_of(
            "minerva_stream_messages_dropped_total{stream=\"simulation\"}",
            |registry| metrics.register(registry),
        );
        // At least what does not fit into the buffer.
        assert!(
            dropped.is_some_and(|dropped| dropped >= 44.0),
            "{dropped:?}"
        );
    }
}
