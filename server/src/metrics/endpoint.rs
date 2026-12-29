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
use hyper_util::rt::{TokioIo, TokioTimer};
use prometheus_client::encoding::prometheus_text;
use prometheus_client::registry::Registry;
use tokio::net::TcpListener;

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

/// Answers scrapes until the runtime it is spawned on shuts down.
pub(crate) async fn serve(listener: TcpListener, registry: Registry) {
    let registry = Arc::new(registry);
    loop {
        let Ok((connection, _)) = listener.accept().await else {
            // Out of file descriptors, most likely. Trying again at once would
            // keep a core busy until there are some.
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        };
        let registry = registry.clone();
        tokio::spawn(async move {
            let answer = service_fn(move |request| {
                let response = respond(&request, &registry);
                async { Ok::<_, Infallible>(response) }
            });
            // Whatever goes wrong here is between the two ends of the connection,
            // and Prometheus reports it as a failed scrape.
            let _ = http1::Builder::new()
                // Without a timer, a client that sends nothing is kept for ever.
                .timer(TokioTimer::new())
                .serve_connection(TokioIo::new(connection), answer)
                .await;
        });
    }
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
    use super::*;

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
