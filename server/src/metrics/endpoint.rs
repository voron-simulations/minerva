//! The HTTP listener Prometheus scrapes. Apart from the gRPC one, so that opening
//! that to a network does not open this too.

use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::header::CONTENT_TYPE;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use prometheus_client::encoding::prometheus_text;
use prometheus_client::registry::Registry;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

/// Where every adapter serves metrics unless told otherwise. Loopback because the
/// endpoint has no authentication, and 9464 because that is what the Prometheus
/// exporters of OpenTelemetry use.
pub const DEFAULT_METRICS_ADDR: SocketAddr =
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9464));

/// What became of the metrics endpoint. A failure is not an error of the server,
/// which runs without it; the adapter tells the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetricsEndpoint {
    Listening(SocketAddr),
    /// With the reason.
    Failed(String),
}

/// Picks the address for [`crate::ServerConfig::metrics_addr`] from what the
/// operator configured, if anything. Empty counts as nothing, as
/// `Environment=MINERVA_METRICS_ADDR=` in a unit file means. Text that is not an
/// address also leaves the default, along with a problem to report: metrics are
/// no reason to keep a server from starting.
pub fn resolve_metrics_addr(
    configured: Option<&str>,
    default: SocketAddr,
) -> (SocketAddr, Option<String>) {
    let Some(text) = configured.filter(|text| !text.is_empty()) else {
        return (default, None);
    };
    match text.parse() {
        Ok(addr) => (addr, None),
        Err(err) => {
            let problem =
                format!("invalid metrics address {text:?}: {err}, using {default} instead");
            (default, Some(problem))
        }
    }
}

pub(crate) async fn bind(addr: SocketAddr) -> Result<(TcpListener, SocketAddr), String> {
    let bound = async {
        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        Ok((listener, local_addr))
    };
    bound
        .await
        .map_err(|err: std::io::Error| format!("cannot serve metrics on {addr}: {err}"))
}

/// How much of the server's file descriptors and memory clients of the endpoint can
/// hold, since anyone who reaches it can connect.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// Prometheus and a few people looking at the page need far fewer.
    connections: usize,
    /// From accepting a connection to closing it. As long as Prometheus waits for a
    /// scrape by default.
    duration: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connections: 16,
            duration: Duration::from_secs(10),
        }
    }
}

/// Answers scrapes until the runtime it is spawned on shuts down.
pub(crate) async fn serve(listener: TcpListener, registry: Registry, limits: Limits) {
    let registry = Arc::new(registry);
    let slots = Arc::new(Semaphore::new(limits.connections));
    loop {
        let Ok((connection, _)) = listener.accept().await else {
            // Out of file descriptors, most likely. Trying again at once would
            // keep a core busy until there are some.
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        };
        // Closes the connection rather than letting it wait, as those that wait
        // would hold file descriptors as well.
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let registry = registry.clone();
        tokio::spawn(async move {
            answer(connection, registry, limits.duration).await;
            drop(slot);
        });
    }
}

/// Answers one request and closes the connection, after `limit` at the latest: a
/// client can stop reading, or not send anything to begin with.
async fn answer(connection: TcpStream, registry: Arc<Registry>, limit: Duration) {
    let service = service_fn(move |request| {
        let response = respond(&request, &registry);
        async { Ok::<_, Infallible>(response) }
    });
    let served = http1::Builder::new()
        // Between scrapes the connection would only take up a slot.
        .keep_alive(false)
        .serve_connection(TokioIo::new(connection), service);
    // Whatever goes wrong here is between the two ends of the connection, and
    // Prometheus reports it as a failed scrape.
    let _ = tokio::time::timeout(limit, served).await;
}

fn respond(request: &Request<Incoming>, registry: &Registry) -> Response<Full<Bytes>> {
    if request.method() != Method::GET || request.uri().path() != "/metrics" {
        return status(StatusCode::NOT_FOUND);
    }
    let mut text = String::new();
    // Writing to a `String` does not fail, so this would be a faulty collector.
    if prometheus_text::encode(&mut text, registry).is_err() {
        return status(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let mut response = Response::new(Full::from(text));
    response.headers_mut().insert(
        CONTENT_TYPE,
        hyper::header::HeaderValue::from_static(prometheus_text::CONTENT_TYPE),
    );
    response
}

fn status(status: StatusCode) -> Response<Full<Bytes>> {
    let mut response = Response::default();
    *response.status_mut() = status;
    response
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    const ANY_PORT: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));
    const REQUEST: &[u8] = b"GET /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n";

    async fn listen() -> (TcpListener, SocketAddr) {
        match bind(ANY_PORT).await {
            Ok(bound) => bound,
            Err(err) => panic!("{err}"),
        }
    }

    async fn connect(addr: SocketAddr) -> TcpStream {
        match TcpStream::connect(addr).await {
            Ok(connection) => connection,
            Err(err) => panic!("cannot connect: {err}"),
        }
    }

    /// Everything the server sends until it closes the connection. How it does that
    /// does not matter: it is a reset if the server had something left to read.
    async fn read_all(connection: &mut TcpStream) -> Vec<u8> {
        let mut received = Vec::new();
        let read = connection.read_to_end(&mut received);
        let closed = tokio::time::timeout(Duration::from_secs(30), read).await;
        assert!(closed.is_ok(), "the server left the connection open");
        received
    }

    async fn scrape(addr: SocketAddr) -> Vec<u8> {
        let mut connection = connect(addr).await;
        let _ = connection.write_all(REQUEST).await;
        read_all(&mut connection).await
    }

    #[tokio::test]
    async fn a_client_that_does_not_read_is_dropped() {
        // More than the buffers of both sockets hold.
        const SIZE: usize = 64 << 20;
        const LIMIT: Duration = Duration::from_millis(300);
        let mut registry = Registry::default();
        let gauge = prometheus_client::metrics::gauge::Gauge::<i64>::default();
        registry.register("big", "x".repeat(SIZE), gauge);

        let (listener, addr) = listen().await;
        let mut client = connect(addr).await;
        let Ok((connection, _)) = listener.accept().await else {
            panic!("not accepted");
        };
        assert!(client.write_all(REQUEST).await.is_ok());

        let started = Instant::now();
        let answered = answer(connection, Arc::new(registry), LIMIT);
        let done = tokio::time::timeout(Duration::from_secs(30), answered).await;
        assert!(done.is_ok(), "the client is still being served");
        assert!(started.elapsed() >= LIMIT);
        let received = read_all(&mut client).await;
        assert!(received.starts_with(b"HTTP/1.1 200 "), "never answered");
        assert!(received.len() < SIZE);
    }

    #[tokio::test]
    async fn connections_beyond_the_limit_are_closed_and_do_not_outlast_the_others() {
        let limits = Limits {
            connections: 2,
            duration: Duration::from_secs(600),
        };
        let (listener, addr) = listen().await;
        tokio::spawn(serve(listener, Registry::default(), limits));

        // They send nothing, and are accepted before all that follow.
        let silent = [connect(addr).await, connect(addr).await];
        for _ in 0..20 {
            assert_eq!(scrape(addr).await, b"");
        }

        drop(silent);
        let mut response = Vec::new();
        for _ in 0..500 {
            response = scrape(addr).await;
            if !response.is_empty() {
                break;
            }
            // The server has yet to notice that they are gone.
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(response.starts_with(b"HTTP/1.1 200 "), "{response:?}");
    }

    #[tokio::test]
    async fn a_connection_is_closed_after_one_answer() {
        let (listener, addr) = listen().await;
        tokio::spawn(serve(listener, Registry::default(), Limits::default()));
        // `scrape` does not ask for it, and waits for less than the time limit
        // would take.
        let scraped = tokio::time::timeout(Duration::from_secs(5), scrape(addr)).await;
        assert!(scraped.is_ok_and(|response| response.starts_with(b"HTTP/1.1 200 ")));
    }

    #[test]
    fn metrics_are_served_on_loopback_by_default() {
        assert!(DEFAULT_METRICS_ADDR.ip().is_loopback());
        for nothing in [None, Some("")] {
            let resolved = resolve_metrics_addr(nothing, DEFAULT_METRICS_ADDR);
            assert_eq!(resolved, (DEFAULT_METRICS_ADDR, None), "{nothing:?}");
        }
        let config = crate::ServerConfig::default();
        assert_eq!(config.metrics_addr, DEFAULT_METRICS_ADDR);
    }

    #[test]
    fn a_configured_address_replaces_the_default() {
        let (addr, problem) = resolve_metrics_addr(Some("0.0.0.0:9500"), DEFAULT_METRICS_ADDR);
        assert_eq!(addr.to_string(), "0.0.0.0:9500");
        assert_eq!(problem, None);
    }

    #[test]
    fn an_invalid_address_is_reported_and_leaves_the_default() {
        for bad in ["9464", "localhost:9464", "off"] {
            let (addr, problem) = resolve_metrics_addr(Some(bad), DEFAULT_METRICS_ADDR);
            assert_eq!(addr, DEFAULT_METRICS_ADDR);
            assert!(
                problem.is_some_and(|problem| problem.contains(bad)),
                "{bad}"
            );
        }
    }
}
