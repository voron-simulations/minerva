//! Metrics of what goes over the wire: requests, and the messages and subscribers
//! of the two update streams.

use std::fmt::{self, Write as _};
use std::pin::Pin;
use std::task::{Context, Poll};

use http_body_util::BodyExt as _;
use hyper::{Request, Response};
use prometheus_client::encoding::{EncodeLabelSet, EncodeLabelValue, LabelValueEncoder};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;
use tonic::Code;
use tonic::body::Body;
use tonic::codegen::Service;
use tower_layer::Layer;

use super::with_series;

label_enum! {
    /// An RPC whose response goes on for as long as the client wants.
    pub(crate) enum Stream {
        Group => "group",
        Simulation => "simulation",
    }
}

label_enum! {
    pub(crate) enum StreamMessage {
        /// One of the groups that existed when the client subscribed.
        GroupSnapshot => "group_snapshot",
        GroupUpserted => "group_upserted",
        GroupRemoved => "group_removed",
        /// The state at the time the client subscribed.
        SimulationSnapshot => "simulation_snapshot",
        SimulationState => "simulation_state",
    }
}

label_enum! {
    /// Why a subscriber is no longer connected.
    pub(crate) enum Disconnect {
        ClientGone => "client_gone",
        /// It fell too far behind and was aborted.
        Lagged => "lagged",
        /// Also if only the task that served it ended early.
        ServerStopped => "server_stopped",
    }
}

label_enum! {
    enum Method {
        SendCommand => "CommandService/SendCommand",
        ListGroups => "GroupService/ListGroups",
        GetGroup => "GroupService/GetGroup",
        SubscribeGroupUpdates => "GroupService/SubscribeGroupUpdates",
        ListLocations => "LocationService/ListLocations",
        GetSimulationInfo => "SimulationService/GetSimulationInfo",
        SubscribeSimulationUpdates => "SimulationService/SubscribeSimulationUpdates",
        GetUnit => "UnitService/GetUnit",
        ListUnits => "UnitService/ListUnits",
        /// The path is the client's to choose, so it cannot be a label itself.
        Other => "other",
    }
}

impl Method {
    fn from_path(path: &str) -> Self {
        path.strip_prefix("/minerva.v1.")
            .and_then(|name| Self::ALL.iter().find(|method| method.as_str() == name))
            .copied()
            .unwrap_or(Self::Other)
    }

    fn stream(self) -> Option<Stream> {
        match self {
            Self::SubscribeGroupUpdates => Some(Stream::Group),
            Self::SubscribeSimulationUpdates => Some(Stream::Simulation),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct GrpcCode(Code);

impl EncodeLabelValue for GrpcCode {
    fn encode(&self, encoder: &mut LabelValueEncoder) -> fmt::Result {
        write!(encoder, "{:?}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EncodeLabelSet)]
struct RequestLabels {
    method: Method,
    code: GrpcCode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EncodeLabelSet)]
struct MessageLabels {
    kind: StreamMessage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EncodeLabelSet)]
struct StreamLabels {
    stream: Stream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EncodeLabelSet)]
struct DisconnectLabels {
    stream: Stream,
    reason: Disconnect,
}

/// Cloning it clones handles to the same metrics.
#[derive(Clone)]
pub(crate) struct GrpcMetrics {
    requests: Family<RequestLabels, Counter>,
    messages_sent: Family<MessageLabels, Counter>,
    bytes_sent: Family<StreamLabels, Counter>,
    messages_dropped: Family<StreamLabels, Counter>,
    clients: Family<StreamLabels, Gauge>,
    connected: Family<StreamLabels, Counter>,
    disconnected: Family<DisconnectLabels, Counter>,
}

impl Default for GrpcMetrics {
    fn default() -> Self {
        let streams = || Stream::ALL.iter().map(|&stream| StreamLabels { stream });
        let methods = Method::ALL
            .iter()
            .filter(|&&method| method != Method::Other);
        let messages = StreamMessage::ALL.iter();
        let disconnects = streams().flat_map(|StreamLabels { stream }| {
            Disconnect::ALL
                .iter()
                .map(move |&reason| DisconnectLabels { stream, reason })
        });
        Self {
            // Not every method with every code: most of those cannot happen.
            requests: with_series(
                Family::default(),
                methods.map(|&method| RequestLabels {
                    method,
                    code: GrpcCode(Code::Ok),
                }),
            ),
            messages_sent: with_series(
                Family::default(),
                messages.map(|&kind| MessageLabels { kind }),
            ),
            bytes_sent: with_series(Family::default(), streams()),
            messages_dropped: with_series(Family::default(), streams()),
            clients: with_series(Family::default(), streams()),
            connected: with_series(Family::default(), streams()),
            disconnected: with_series(Family::default(), disconnects),
        }
    }
}

impl GrpcMetrics {
    pub(crate) fn subscribed(&self, stream: Stream) -> Subscriber {
        let labels = StreamLabels { stream };
        self.connected.get_or_create(&labels).inc();
        self.clients.get_or_create(&labels).inc();
        Subscriber {
            metrics: self.clone(),
            stream,
            reason: Disconnect::ServerStopped,
        }
    }

    pub(crate) fn register(&self, registry: &mut Registry) {
        registry.register(
            "minerva_grpc_requests",
            "Requests, by method and status code. A stream counts once, with the code it started with",
            self.requests.clone(),
        );
        registry.register(
            "minerva_stream_messages_sent",
            "Messages sent to subscribers, by kind, counted once per subscriber",
            self.messages_sent.clone(),
        );
        registry.register(
            "minerva_stream_bytes_sent",
            "Bytes of messages sent to subscribers, with gRPC's framing but without that of HTTP/2 and TCP",
            self.bytes_sent.clone(),
        );
        registry.register(
            "minerva_stream_messages_dropped",
            "Updates that were overwritten before a subscriber that lags behind could be sent them",
            self.messages_dropped.clone(),
        );
        registry.register(
            "minerva_stream_clients",
            "Subscribers connected now",
            self.clients.clone(),
        );
        registry.register(
            "minerva_stream_clients_connected",
            "Subscriptions started",
            self.connected.clone(),
        );
        registry.register(
            "minerva_stream_clients_disconnected",
            "Subscriptions ended, by reason",
            self.disconnected.clone(),
        );
    }
}

/// A subscriber that was counted as connected. Counts it as disconnected when
/// dropped, so that it does not stay in the number of those connected if the task
/// that serves it is cancelled or panics.
pub(crate) struct Subscriber {
    metrics: GrpcMetrics,
    stream: Stream,
    reason: Disconnect,
}

impl Subscriber {
    pub(crate) fn sent(&self, kind: StreamMessage) {
        self.metrics
            .messages_sent
            .get_or_create(&MessageLabels { kind })
            .inc();
    }

    pub(crate) fn dropped(&self, messages: u64) {
        let stream = self.stream;
        self.metrics
            .messages_dropped
            .get_or_create(&StreamLabels { stream })
            .inc_by(messages);
    }

    pub(crate) fn disconnected(mut self, reason: Disconnect) {
        self.reason = reason;
    }
}

impl Drop for Subscriber {
    fn drop(&mut self) {
        let Self { stream, reason, .. } = *self;
        self.metrics
            .clients
            .get_or_create(&StreamLabels { stream })
            .dec();
        self.metrics
            .disconnected
            .get_or_create(&DisconnectLabels { stream, reason })
            .inc();
    }
}

/// Counts requests, and the bytes of the streams. Down here because this is where
/// the encoded messages come by; anywhere else they would have to be measured.
#[derive(Clone)]
pub(crate) struct GrpcMetricsLayer(pub(crate) GrpcMetrics);

impl<S> Layer<S> for GrpcMetricsLayer {
    type Service = CountRequests<S>;

    fn layer(&self, inner: S) -> Self::Service {
        CountRequests {
            inner,
            metrics: self.0.clone(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct CountRequests<S> {
    inner: S,
    metrics: GrpcMetrics,
}

impl<S, B> Service<Request<B>> for CountRequests<S>
where
    S: Service<Request<B>, Response = Response<Body>>,
    S::Future: Send + 'static,
    S::Error: 'static,
{
    type Response = Response<Body>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request<B>) -> Self::Future {
        let method = Method::from_path(request.uri().path());
        let metrics = self.metrics.clone();
        let response = self.inner.call(request);
        Box::pin(async move {
            let response = response.await?;
            // tonic puts the status of a failed call in the headers, and that of
            // one that has a body after it.
            let code = response
                .headers()
                .get("grpc-status")
                .map_or(Code::Ok, |status| Code::from_bytes(status.as_bytes()));
            let labels = RequestLabels {
                method,
                code: GrpcCode(code),
            };
            metrics.requests.get_or_create(&labels).inc();
            let Some(stream) = method.stream() else {
                return Ok(response);
            };
            let bytes_sent = metrics
                .bytes_sent
                .get_or_create_owned(&StreamLabels { stream });
            Ok(response.map(|body| {
                Body::new(body.map_frame(move |frame| {
                    if let Some(data) = frame.data_ref() {
                        bytes_sent.inc_by(data.len() as u64);
                    }
                    frame
                }))
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::value_of;

    /// Connected now, and disconnected for `reason`.
    fn clients(metrics: &GrpcMetrics, reason: Disconnect) -> [Option<f64>; 2] {
        let ended = format!(
            "minerva_stream_clients_disconnected_total{{stream=\"group\",reason=\"{}\"}}",
            reason.as_str()
        );
        ["minerva_stream_clients{stream=\"group\"}", &ended]
            .map(|series| value_of(series, |registry| metrics.register(registry)))
    }

    #[test]
    fn a_subscriber_is_disconnected_once_whatever_the_reason() {
        for &reason in Disconnect::ALL {
            let metrics = GrpcMetrics::default();
            let subscriber = metrics.subscribed(Stream::Group);
            assert_eq!(clients(&metrics, reason), [Some(1.0), Some(0.0)]);
            subscriber.disconnected(reason);
            assert_eq!(clients(&metrics, reason), [Some(0.0), Some(1.0)]);
        }
    }

    #[tokio::test]
    async fn a_subscriber_whose_task_ends_early_is_disconnected() {
        let metrics = GrpcMetrics::default();
        let subscriber = metrics.subscribed(Stream::Group);
        let cancelled = tokio::spawn(async move {
            std::future::pending::<()>().await;
            subscriber.disconnected(Disconnect::ClientGone);
        });
        let subscriber = metrics.subscribed(Stream::Group);
        let panicking = tokio::spawn(async move {
            let _subscriber = subscriber;
            panic!("on purpose");
        });
        let stopped = Disconnect::ServerStopped;
        assert_eq!(clients(&metrics, stopped), [Some(2.0), Some(0.0)]);

        cancelled.abort();
        assert!(cancelled.await.is_err_and(|err| err.is_cancelled()));
        assert!(panicking.await.is_err_and(|err| err.is_panic()));
        assert_eq!(clients(&metrics, stopped), [Some(0.0), Some(2.0)]);
    }
}
