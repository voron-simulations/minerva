//! The metrics endpoint as Prometheus sees it: scraped over HTTP from a server that
//! a gRPC client and an engine are using.

use std::fmt::Debug;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use minerva_server::proto::command_service_client::CommandServiceClient;
use minerva_server::proto::group_service_client::GroupServiceClient;
use minerva_server::proto::location_service_client::LocationServiceClient;
use minerva_server::proto::send_command_request::Command as Oneof;
use minerva_server::proto::simulation_service_client::SimulationServiceClient;
use minerva_server::proto::unit_service_client::UnitServiceClient;
use minerva_server::proto::*;
use minerva_server::{
    AdapterMetrics, CommandId, CommandKind, CommandOutcome, CommandSink, GroupId, MetricsEndpoint,
    ServerConfig, ServerHandle, UnitId,
};
use prometheus_client::metrics::counter::Counter;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_stream::StreamExt;

const ANY_PORT: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

fn expect<T, E: Debug>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(err) => panic!("unexpected error: {err:?}"),
    }
}

fn expect_some<T>(value: Option<T>) -> T {
    match value {
        Some(value) => value,
        None => panic!("expected Some, got None"),
    }
}

/// Leaves commands to the test.
struct Engine(mpsc::UnboundedSender<CommandId>);

impl CommandSink for Engine {
    fn supported(&self) -> &[CommandKind] {
        &[CommandKind::Move, CommandKind::Stop]
    }

    fn dispatch(&self, id: CommandId, _command: &minerva_server::Command) {
        let _ = self.0.send(id);
    }
}

fn spawn_with(
    metrics_addr: SocketAddr,
    adapter: AdapterMetrics,
) -> (ServerHandle, mpsc::UnboundedReceiver<CommandId>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let config = ServerConfig {
        addr: ANY_PORT,
        command_timeout: Duration::from_millis(500),
        metrics_addr,
    };
    let handle = expect(ServerHandle::spawn(config, Arc::new(Engine(tx)), adapter));
    (handle, rx)
}

fn spawn() -> (ServerHandle, mpsc::UnboundedReceiver<CommandId>) {
    spawn_with(ANY_PORT, AdapterMetrics::new("test", "1.2.3"))
}

fn metrics_addr(handle: &ServerHandle) -> SocketAddr {
    match handle.metrics() {
        MetricsEndpoint::Listening(addr) => *addr,
        failed => panic!("{failed:?}"),
    }
}

/// Sends a request and returns the whole response, headers included.
async fn request(addr: SocketAddr, method: &str, path: &str) -> String {
    let mut connection = expect(TcpStream::connect(addr).await);
    let request = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    expect(connection.write_all(request.as_bytes()).await);
    let mut response = String::new();
    expect(connection.read_to_string(&mut response).await);
    response
}

async fn scrape(handle: &ServerHandle) -> String {
    let response = request(metrics_addr(handle), "GET", "/metrics").await;
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
    response
}

fn value(text: &str, series: &str) -> f64 {
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' '));
    match line {
        Some(value) => expect(value.parse()),
        None => panic!("no {series} in:\n{text}"),
    }
}

/// Scrapes until `series` has a value. The server counts a message after it sent
/// it, so the client can be ahead.
async fn wait_for(handle: &ServerHandle, series: &str, expected: f64) -> String {
    let mut text = String::new();
    for _ in 0..200 {
        text = scrape(handle).await;
        if value(&text, series) == expected {
            return text;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{series} never got to {expected}:\n{text}");
}

fn url(handle: &ServerHandle) -> String {
    format!("http://{}", handle.local_addr())
}

fn a_group(id: &str, side: Side) -> Group {
    Group {
        id: id.to_string(),
        side: side as i32,
        ..Default::default()
    }
}

fn a_unit(id: &str, category: UnitCategory) -> Unit {
    Unit {
        id: id.to_string(),
        category: category as i32,
        ..Default::default()
    }
}

fn a_move(group_id: &str) -> SendCommandRequest {
    let command = Oneof::Move(MoveCommand {
        group_id: group_id.to_string(),
        position: Some(CommandTarget::default()),
    });
    SendCommandRequest {
        command: Some(command),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scrape_describes_the_server_and_nothing_else_is_served() {
    let (handle, _rx) = spawn();
    let text = scrape(&handle).await;
    assert!(
        text.to_lowercase()
            .contains("content-type: text/plain; version=0.0.4"),
        "{text}"
    );
    let build_info = r#"minerva_build_info{adapter="test",version="1.2.3"}"#;
    assert_eq!(value(&text, build_info), 1.0);
    assert!(value(&text, "minerva_server_start_time_seconds") > 1.7e9);

    // Every metric explains itself.
    let types = text.lines().filter_map(|line| line.strip_prefix("# TYPE "));
    let mut described = 0;
    for name in types.filter_map(|line| line.split(' ').next()) {
        assert!(name.starts_with("minerva_"), "{name}");
        assert!(text.contains(&format!("# HELP {name} ")), "{name}");
        described += 1;
    }
    assert!(described >= 17, "{described}:\n{text}");

    let addr = metrics_addr(&handle);
    for (method, path) in [("GET", "/"), ("GET", "/metrics/x"), ("POST", "/metrics")] {
        let response = request(addr, method, path).await;
        assert!(response.starts_with("HTTP/1.1 404 "), "{method} {path}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn metrics_of_the_adapter_are_served_too() {
    let mut adapter = AdapterMetrics::new("test", "1.2.3");
    let counter = Counter::<u64>::default();
    adapter
        .registry
        .register("minerva_test_events", "Events", counter.clone());
    let (handle, _rx) = spawn_with(ANY_PORT, adapter);
    counter.inc();
    assert_eq!(
        value(&scrape(&handle).await, "minerva_test_events_total"),
        1.0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_port_that_is_taken_only_costs_the_metrics() {
    let (first, _rx) = spawn();
    let taken = metrics_addr(&first);
    let (second, _rx) = spawn_with(taken, AdapterMetrics::new("test", "1.2.3"));
    match second.metrics() {
        MetricsEndpoint::Failed(reason) => {
            assert!(reason.contains(&taken.to_string()), "{reason}");
        }
        listening => panic!("{listening:?}"),
    }
    second.state().upsert_group(a_group("g1", Side::Blufor));
    let mut client = expect(GroupServiceClient::connect(url(&second)).await);
    let groups = expect(client.list_groups(ListGroupsRequest { side: None }).await);
    assert_eq!(groups.into_inner().groups.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn updates_from_the_engine_are_counted_by_kind() {
    let (handle, _rx) = spawn();
    let updates = |kind: &str| format!(r#"minerva_engine_updates_received_total{{kind="{kind}"}}"#);
    let last_update = "minerva_state_last_update_timestamp_seconds";
    let before = scrape(&handle).await;
    assert_eq!(value(&before, last_update), 0.0);

    let state = handle.state();
    state.upsert_group(a_group("g1", Side::Blufor));
    state.upsert_group_with_units(a_group("g1", Side::Blufor), Vec::new());
    state.remove_group(&GroupId::from("g1"));
    state.upsert_unit(a_unit("u1", UnitCategory::Ship));
    state.remove_unit(&UnitId::from("u1"));
    state.set_simulation_state(SimulationStateUpdate::default());
    state.set_locations(Vec::new());
    state.clear();

    let after = scrape(&handle).await;
    for (kind, count) in [
        ("group_upsert", 2.0),
        ("group_removal", 1.0),
        ("unit_upsert", 1.0),
        ("unit_removal", 1.0),
        ("simulation_info", 0.0),
        ("simulation_state", 1.0),
        ("locations", 1.0),
        ("reset", 1.0),
    ] {
        assert_eq!(value(&before, &updates(kind)), 0.0, "{kind}");
        assert_eq!(value(&after, &updates(kind)), count, "{kind}");
    }
    assert!(value(&after, last_update) > 1.7e9);
}

#[tokio::test(flavor = "multi_thread")]
async fn groups_and_units_are_counted_by_what_they_are() {
    let (handle, _rx) = spawn();
    let state = handle.state();
    let units = vec![
        a_unit("u1", UnitCategory::Infantry),
        a_unit("u2", UnitCategory::Infantry),
        a_unit("u3", UnitCategory::Helicopter),
    ];
    state.upsert_group_with_units(a_group("g1", Side::Blufor), units);
    state.upsert_group(a_group("g2", Side::Opfor));
    state.upsert_group(a_group("g3", Side::Opfor));
    // Its group was never reported, so nobody knows its side.
    state.upsert_unit(a_unit("u4", UnitCategory::Ship));

    let text = scrape(&handle).await;
    for (side, count) in [
        ("blufor", 1.0),
        ("opfor", 2.0),
        ("independent", 0.0),
        ("civilian", 0.0),
        ("unspecified", 0.0),
    ] {
        let series = format!(r#"minerva_groups{{side="{side}"}}"#);
        assert_eq!(value(&text, &series), count, "{side}");
    }
    for (side, category, count) in [
        ("blufor", "infantry", 2.0),
        ("blufor", "helicopter", 1.0),
        ("blufor", "ship", 0.0),
        ("opfor", "infantry", 0.0),
        ("unspecified", "ship", 1.0),
    ] {
        let series = format!(r#"minerva_units{{side="{side}",category="{category}"}}"#);
        assert_eq!(value(&text, &series), count, "{side} {category}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn group_subscribers_and_what_they_are_sent_are_counted() {
    let (handle, _rx) = spawn();
    let sent = |kind: &str| format!(r#"minerva_stream_messages_sent_total{{kind="{kind}"}}"#);
    let bytes = r#"minerva_stream_bytes_sent_total{stream="group"}"#;
    let clients = r#"minerva_stream_clients{stream="group"}"#;
    handle.state().upsert_group(a_group("g1", Side::Blufor));
    handle.state().upsert_group(a_group("g2", Side::Opfor));

    let mut client = expect(GroupServiceClient::connect(url(&handle)).await);
    let request = SubscribeGroupUpdatesRequest {
        side: Some(Side::Blufor as i32),
    };
    let mut stream = expect(client.subscribe_group_updates(request).await).into_inner();
    expect(expect_some(stream.next().await));
    let text = wait_for(&handle, &sent("group_snapshot"), 1.0).await;
    assert_eq!(value(&text, clients), 1.0);
    let connected = r#"minerva_stream_clients_connected_total{stream="group"}"#;
    assert_eq!(value(&text, connected), 1.0);
    let after_snapshot = value(&text, bytes);
    // The 5 bytes in front of every message, and at least the group's id.
    assert!(after_snapshot >= 9.0, "{after_snapshot}");

    // Another side's, which this subscriber is not sent.
    handle.state().upsert_group(Group {
        has_task: true,
        ..a_group("g2", Side::Opfor)
    });
    handle.state().upsert_group(Group {
        has_task: true,
        ..a_group("g1", Side::Blufor)
    });
    handle.state().remove_group(&GroupId::from("g1"));
    for _ in 0..2 {
        expect(expect_some(stream.next().await));
    }
    let text = wait_for(&handle, &sent("group_removed"), 1.0).await;
    assert_eq!(value(&text, &sent("group_upserted")), 1.0);
    assert!(value(&text, bytes) > after_snapshot);

    drop(stream);
    let text = wait_for(&handle, clients, 0.0).await;
    let gone = r#"minerva_stream_clients_disconnected_total{stream="group",reason="client_gone"}"#;
    assert_eq!(value(&text, gone), 1.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn simulation_subscribers_and_what_they_are_sent_are_counted() {
    let (handle, _rx) = spawn();
    let sent = |kind: &str| format!(r#"minerva_stream_messages_sent_total{{kind="{kind}"}}"#);
    let update = |simulation_time| SimulationStateUpdate {
        simulation_time,
        ..Default::default()
    };
    handle.state().set_simulation_state(update(1));
    let mut client = expect(SimulationServiceClient::connect(url(&handle)).await);
    let request = SubscribeSimulationUpdatesRequest {};
    let mut stream = expect(client.subscribe_simulation_updates(request).await).into_inner();
    expect(expect_some(stream.next().await));
    handle.state().set_simulation_state(update(2));
    expect(expect_some(stream.next().await));

    let text = wait_for(&handle, &sent("simulation_state"), 1.0).await;
    assert_eq!(value(&text, &sent("simulation_snapshot")), 1.0);
    assert_eq!(
        value(&text, r#"minerva_stream_clients{stream="simulation"}"#),
        1.0
    );
    assert!(
        value(
            &text,
            r#"minerva_stream_bytes_sent_total{stream="simulation"}"#
        ) > 10.0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_are_counted_by_kind_and_result() {
    let (handle, mut dispatched) = spawn();
    handle.state().upsert_group(a_group("g1", Side::Blufor));
    let client = expect(CommandServiceClient::connect(url(&handle)).await);
    let send = |request: SendCommandRequest| {
        let mut client = client.clone();
        tokio::spawn(async move { client.send_command(request).await })
    };
    let completed = |kind: &str, result: &str| {
        format!(r#"minerva_commands_completed_total{{kind="{kind}",result="{result}"}}"#)
    };
    let pending = "minerva_commands_pending";

    // Carried out, refused by the adapter, and never answered.
    for outcome in [
        Some(CommandOutcome::Success),
        Some(CommandOutcome::Failure("no".to_string())),
        None,
    ] {
        let reply = send(a_move("g1"));
        let id = expect_some(dispatched.recv().await);
        assert_eq!(value(&scrape(&handle).await, pending), 1.0);
        if let Some(outcome) = outcome {
            assert!(handle.dispatcher().complete(id, outcome));
        }
        expect(expect(reply.await));
    }
    // Cancelled along with the mission.
    let reply = send(a_move("g1"));
    expect_some(dispatched.recv().await);
    handle.dispatcher().cancel_all();
    let response = expect(expect(reply.await)).into_inner();
    assert_eq!(response.reason, "cancelled: outcome unknown");
    // Given up on by the client.
    let reply = send(a_move("g1"));
    expect_some(dispatched.recv().await);
    reply.abort();
    wait_for(&handle, &completed("move", "abandoned"), 1.0).await;

    // Refused before they get to the adapter.
    expect(expect(send(a_move("nobody")).await));
    let without_position = Oneof::Move(MoveCommand {
        group_id: "g1".to_string(),
        position: None,
    });
    let support = Oneof::Support(SupportCommand {
        supporter_group_id: "g1".to_string(),
        supported_group_id: "g2".to_string(),
        support_type: "any".to_string(),
    });
    let response = expect(
        send(SendCommandRequest {
            command: Some(without_position),
        })
        .await,
    );
    assert!(response.is_err());
    expect(expect(
        send(SendCommandRequest {
            command: Some(support),
        })
        .await,
    ));
    // Has no kind to count it under.
    let response = expect(send(SendCommandRequest { command: None }).await);
    let code = response.err().map(|status| status.code());
    assert_eq!(code, Some(tonic::Code::InvalidArgument));

    let text = scrape(&handle).await;
    for (kind, result) in [
        ("move", "success"),
        ("move", "failed"),
        ("move", "timeout"),
        ("move", "cancelled"),
        ("move", "abandoned"),
        ("move", "unknown_target"),
        ("move", "invalid"),
        ("support", "unsupported"),
    ] {
        assert_eq!(
            value(&text, &completed(kind, result)),
            1.0,
            "{kind} {result}"
        );
    }
    let received = |kind: &str| format!(r#"minerva_commands_received_total{{kind="{kind}"}}"#);
    assert_eq!(value(&text, &received("move")), 7.0);
    assert_eq!(value(&text, &received("support")), 1.0);
    assert_eq!(value(&text, pending), 0.0);
    // Only what the adapter was given is timed, and the timeout took its time.
    let duration =
        |part: &str| format!(r#"minerva_command_duration_seconds_{part}{{kind="move"}}"#);
    assert_eq!(value(&text, &duration("count")), 4.0);
    assert!(value(&text, &duration("sum")) >= 0.5);
    let requests = |code: &str| {
        format!(
            r#"minerva_grpc_requests_total{{method="CommandService/SendCommand",code="{code}"}}"#
        )
    };
    assert_eq!(value(&text, &requests("InvalidArgument")), 2.0);
    // The one the client gave up on never got a response.
    assert_eq!(value(&text, &requests("Ok")), 6.0);
}

/// Each method under its own name, so that one added to the contract but not to
/// the metrics shows here at the latest.
#[tokio::test(flavor = "multi_thread")]
async fn requests_are_counted_by_method_and_code() {
    let (handle, _rx) = spawn();
    let mut groups = expect(GroupServiceClient::connect(url(&handle)).await);
    let mut units = expect(UnitServiceClient::connect(url(&handle)).await);
    let mut locations = expect(LocationServiceClient::connect(url(&handle)).await);
    let mut simulation = expect(SimulationServiceClient::connect(url(&handle)).await);

    let nobody = "nobody".to_string();
    expect(groups.list_groups(ListGroupsRequest::default()).await);
    assert!(
        groups
            .get_group(GetGroupRequest { id: nobody.clone() })
            .await
            .is_err()
    );
    expect(
        groups
            .subscribe_group_updates(SubscribeGroupUpdatesRequest::default())
            .await,
    );
    expect(units.list_units(ListUnitsRequest::default()).await);
    assert!(units.get_unit(GetUnitRequest { id: nobody }).await.is_err());
    expect(
        locations
            .list_locations(ListLocationsRequest::default())
            .await,
    );
    assert!(
        simulation
            .get_simulation_info(GetSimulationInfoRequest {})
            .await
            .is_err()
    );
    let request = SubscribeSimulationUpdatesRequest {};
    expect(simulation.subscribe_simulation_updates(request).await);

    // A path of the client's own making.
    let channel = expect(
        expect(tonic::transport::Endpoint::new(url(&handle)))
            .connect()
            .await,
    );
    let mut client = tonic::client::Grpc::new(channel);
    expect(client.ready().await);
    let codec = tonic_prost::ProstCodec::<ListGroupsRequest, ListGroupsResponse>::default();
    let path = tonic::codegen::http::uri::PathAndQuery::from_static("/some.Service/AnyName");
    let request = tonic::Request::new(ListGroupsRequest::default());
    assert!(client.unary(request, path, codec).await.is_err());

    let text = scrape(&handle).await;
    assert!(!text.contains("AnyName"), "{text}");
    for (method, code) in [
        ("GroupService/ListGroups", "Ok"),
        ("GroupService/GetGroup", "NotFound"),
        ("GroupService/SubscribeGroupUpdates", "Ok"),
        ("UnitService/ListUnits", "Ok"),
        ("UnitService/GetUnit", "NotFound"),
        ("LocationService/ListLocations", "Ok"),
        ("SimulationService/GetSimulationInfo", "Unavailable"),
        ("SimulationService/SubscribeSimulationUpdates", "Ok"),
        ("other", "Unimplemented"),
    ] {
        let series = format!(r#"minerva_grpc_requests_total{{method="{method}",code="{code}"}}"#);
        assert_eq!(value(&text, &series), 1.0, "{method}");
    }
}
