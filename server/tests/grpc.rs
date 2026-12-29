//! End-to-end tests against a real [`ServerHandle`] over a real TCP socket,
//! exercising the gRPC surface the same way a client (or the Arma 3 plugin)
//! would.

use std::fmt::Debug;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use minerva_server::geo::TransverseMercator;
use minerva_server::proto::command_service_client::CommandServiceClient;
use minerva_server::proto::group_service_client::GroupServiceClient;
use minerva_server::proto::location_service_client::LocationServiceClient;
use minerva_server::proto::send_command_request::Command as CommandOneof;
use minerva_server::proto::simulation_service_client::SimulationServiceClient;
use minerva_server::proto::subscribe_group_updates_response::Event as GroupEvent;
use minerva_server::proto::unit_service_client::UnitServiceClient;
use minerva_server::proto::{
    CommandResult, CommandTarget, DefendZoneCommand, GetSimulationInfoRequest, GetUnitRequest,
    Group, ListGroupsRequest, ListLocationsRequest, ListUnitsRequest, Location, MoveCommand,
    PatrolCommand, Position, SendCommandRequest, Side, SimulationStateUpdate, StopCommand,
    SubscribeGroupUpdatesRequest, SubscribeGroupUpdatesResponse, SubscribeSimulationUpdatesRequest,
    SupportCommand, Unit, UnitState,
};
use minerva_server::{
    AdapterMetrics, Command, CommandId, CommandKind, CommandSink, GroupId, ServerConfig,
    ServerHandle, SimulationInfo, Target, WorldBounds, proto,
};
use tokio::sync::mpsc;
use tokio_stream::StreamExt;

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

fn upserted_id(response: SubscribeGroupUpdatesResponse) -> Option<String> {
    match response.event {
        Some(GroupEvent::Upserted(group)) => Some(group.id),
        _ => None,
    }
}

fn removed_id(response: SubscribeGroupUpdatesResponse) -> Option<String> {
    match response.event {
        Some(GroupEvent::RemovedId(id)) => Some(id),
        _ => None,
    }
}

fn endpoint(addr: SocketAddr) -> String {
    format!("http://{addr}")
}

/// Forwards every dispatched command to a channel a test can read from and
/// drive (ack, or just let it time out).
struct RecordingSink {
    tx: mpsc::UnboundedSender<(CommandId, Command)>,
    supported: Vec<CommandKind>,
}

impl CommandSink for RecordingSink {
    fn supported(&self) -> &[CommandKind] {
        &self.supported
    }

    fn dispatch(&self, id: CommandId, command: &Command) {
        let _ = self.tx.send((id, command.clone()));
    }
}

fn spawn_server(
    command_timeout: Duration,
) -> (ServerHandle, mpsc::UnboundedReceiver<(CommandId, Command)>) {
    spawn_server_supporting(command_timeout, CommandKind::ALL)
}

fn spawn_server_supporting(
    command_timeout: Duration,
    supported: &[CommandKind],
) -> (ServerHandle, mpsc::UnboundedReceiver<(CommandId, Command)>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let sink = Arc::new(RecordingSink {
        tx,
        supported: supported.to_vec(),
    });
    let addr = expect("127.0.0.1:0".parse());
    let config = ServerConfig {
        addr,
        command_timeout,
        metrics_addr: addr,
    };
    let adapter = AdapterMetrics::new("test", "0.0.0");
    (expect(ServerHandle::spawn(config, sink, adapter)), rx)
}

fn a_unit(id: &str, group_id: &str, position: Position) -> Unit {
    Unit {
        id: id.to_string(),
        group_id: group_id.to_string(),
        category: 0,
        r#type: "B_Soldier_F".to_string(),
        state: Some(UnitState {
            position: Some(position),
            ..Default::default()
        }),
    }
}

fn a_group(id: &str, side: Side) -> Group {
    Group {
        id: id.to_string(),
        side: side as i32,
        readiness: None,
        has_task: false,
        waypoints: Vec::new(),
        units: Vec::new(),
        name: String::new(),
        player_controlled: false,
    }
}

/// A world that has its origin inside, as Arma's never do.
fn simulation_info() -> SimulationInfo {
    SimulationInfo {
        engine: "dcs".to_string(),
        world_name: "Caucasus".to_string(),
        world_bounds: expect(WorldBounds::from_corners([-100.0, -400.0], [200.0, 100.0])),
        geo_reference: None,
        factions: Vec::new(),
        start_sim_time: 0,
        start_real_time: 0,
    }
}

fn move_request(group_id: &str) -> SendCommandRequest {
    SendCommandRequest {
        command: Some(CommandOneof::Move(MoveCommand {
            position: Some(CommandTarget {
                x: 1.0,
                y: 2.0,
                z: Some(3.0),
            }),
            group_id: group_id.to_string(),
        })),
    }
}

fn patrol_request(group_id: &str) -> SendCommandRequest {
    SendCommandRequest {
        command: Some(CommandOneof::Patrol(PatrolCommand {
            group_id: group_id.to_string(),
            waypoints: vec![CommandTarget {
                x: 1.0,
                y: 2.0,
                z: None,
            }],
            r#loop: false,
        })),
    }
}

fn defend_request(group_id: &str, zone_id: &str) -> SendCommandRequest {
    SendCommandRequest {
        command: Some(CommandOneof::DefendZone(DefendZoneCommand {
            group_id: group_id.to_string(),
            zone_id: zone_id.to_string(),
            position: None,
        })),
    }
}

fn support_request(supporter: &str, supported: &str) -> SendCommandRequest {
    SendCommandRequest {
        command: Some(CommandOneof::Support(SupportCommand {
            supporter_group_id: supporter.to_string(),
            supported_group_id: supported.to_string(),
            support_type: "medical".to_string(),
        })),
    }
}

fn stop_request(group_id: &str) -> SendCommandRequest {
    SendCommandRequest {
        command: Some(CommandOneof::Stop(StopCommand {
            group_id: group_id.to_string(),
        })),
    }
}

async fn supported_commands_of(handle: &ServerHandle) -> Vec<i32> {
    let mut simulation =
        expect(SimulationServiceClient::connect(endpoint(handle.local_addr())).await);
    let info = expect(
        simulation
            .get_simulation_info(GetSimulationInfoRequest {})
            .await,
    )
    .into_inner();
    expect_some(info.info).supported_commands
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upsert_unit_is_visible_via_get_and_list() {
    let (handle, _rx) = spawn_server(Duration::from_secs(5));
    let position = Position {
        x: 100.0,
        y: 200.0,
        z: 300.0,
    };
    handle.state().upsert_unit(a_unit("u1", "g1", position));

    let mut units = expect(UnitServiceClient::connect(endpoint(handle.local_addr())).await);

    let got = expect(
        units
            .get_unit(GetUnitRequest {
                id: "u1".to_string(),
            })
            .await,
    )
    .into_inner();
    let got_unit = expect_some(got.unit);
    assert_eq!(got_unit.state.and_then(|s| s.position), Some(position));

    let listed = expect(
        units
            .list_units(ListUnitsRequest {
                side: None,
                group_id: Some("g1".to_string()),
            })
            .await,
    )
    .into_inner();
    assert_eq!(listed.units.len(), 1);
    assert_eq!(listed.units[0].id, "u1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_groups_filters_by_side() {
    let (handle, _rx) = spawn_server(Duration::from_secs(5));
    handle.state().upsert_group(a_group("g1", Side::Blufor));
    handle.state().upsert_group(a_group("g2", Side::Opfor));

    let mut groups = expect(GroupServiceClient::connect(endpoint(handle.local_addr())).await);

    let blufor = expect(
        groups
            .list_groups(ListGroupsRequest {
                side: Some(Side::Blufor as i32),
            })
            .await,
    )
    .into_inner();
    assert_eq!(
        blufor
            .groups
            .iter()
            .map(|g| g.id.as_str())
            .collect::<Vec<_>>(),
        vec!["g1"]
    );

    let all = expect(groups.list_groups(ListGroupsRequest { side: None }).await).into_inner();
    assert_eq!(all.groups.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subscribe_group_updates_yields_snapshot_then_update() {
    let (handle, _rx) = spawn_server(Duration::from_secs(5));
    handle.state().upsert_group(a_group("g1", Side::Blufor));

    let mut groups = expect(GroupServiceClient::connect(endpoint(handle.local_addr())).await);
    let mut stream = expect(
        groups
            .subscribe_group_updates(SubscribeGroupUpdatesRequest { side: None })
            .await,
    )
    .into_inner();

    let snapshot = expect(expect_some(stream.next().await));
    assert_eq!(upserted_id(snapshot), Some("g1".to_string()));

    handle.state().upsert_group(a_group("g2", Side::Opfor));
    let update = expect(expect_some(stream.next().await));
    assert_eq!(upserted_id(update), Some("g2".to_string()));

    handle.state().remove_group(&GroupId::from("g1"));
    let removal = expect(expect_some(stream.next().await));
    assert_eq!(removed_id(removal), Some("g1".to_string()));
}

fn upserted_units(response: SubscribeGroupUpdatesResponse) -> Option<Vec<String>> {
    match response.event {
        Some(GroupEvent::Upserted(group)) => {
            Some(group.units.into_iter().map(|unit| unit.id).collect())
        }
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_stream_carries_unit_moves_and_membership_changes() {
    let (handle, _rx) = spawn_server(Duration::from_secs(5));
    let origin = Position {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    handle.state().upsert_group_with_units(
        a_group("g1", Side::Blufor),
        vec![a_unit("u1", "g1", origin)],
    );

    let mut groups = expect(GroupServiceClient::connect(endpoint(handle.local_addr())).await);
    let mut stream = expect(
        groups
            .subscribe_group_updates(SubscribeGroupUpdatesRequest { side: None })
            .await,
    )
    .into_inner();

    let snapshot = expect(expect_some(stream.next().await));
    assert_eq!(upserted_units(snapshot), Some(vec!["u1".to_string()]));

    // A unit moving (still the sole member) re-broadcasts the group with
    // its updated state.
    let moved = Position {
        x: 10.0,
        y: 0.0,
        z: 0.0,
    };
    handle
        .state()
        .upsert_group_with_units(a_group("g1", Side::Blufor), vec![a_unit("u1", "g1", moved)]);
    let update = expect(expect_some(stream.next().await));
    let group = match update.event {
        Some(GroupEvent::Upserted(group)) => group,
        other => panic!("expected an upsert, got {other:?}"),
    };
    assert_eq!(
        group.units[0].state.as_ref().and_then(|s| s.position),
        Some(moved)
    );

    // Replacing the member set with a second unit drops the first one from
    // the group's joined view -- and since it had nowhere else to belong,
    // it's gone from the cache entirely, not just detached.
    handle.state().upsert_group_with_units(
        a_group("g1", Side::Blufor),
        vec![a_unit("u2", "g1", origin)],
    );
    let replaced = expect(expect_some(stream.next().await));
    assert_eq!(upserted_units(replaced), Some(vec!["u2".to_string()]));

    let mut units = expect(UnitServiceClient::connect(endpoint(handle.local_addr())).await);
    let listed = expect(
        units
            .list_units(ListUnitsRequest {
                side: None,
                group_id: None,
            })
            .await,
    )
    .into_inner();
    assert_eq!(
        listed
            .units
            .iter()
            .map(|u| u.id.as_str())
            .collect::<Vec<_>>(),
        vec!["u2"]
    );
}

// A lagged subscriber being aborted (rather than silently resynced) is
// tested at the unit level, inside src/services/group.rs and
// src/services/simulation.rs: driving the real gRPC transport hard enough
// to overflow the broadcast channel isn't reliable from here, since the
// forwarding task keeps draining it as long as *anything* downstream is
// accepting bytes, whether or not this test calls `stream.next()`.

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_locations_filters_by_owner_side() {
    let (handle, _rx) = spawn_server(Duration::from_secs(5));
    handle.state().set_locations(vec![
        Location {
            id: "l1".to_string(),
            owner: Side::Blufor as i32,
            ..Default::default()
        },
        Location {
            id: "l2".to_string(),
            owner: Side::Opfor as i32,
            ..Default::default()
        },
    ]);

    let mut locations = expect(LocationServiceClient::connect(endpoint(handle.local_addr())).await);

    let blufor = expect(
        locations
            .list_locations(ListLocationsRequest {
                side: Some(Side::Blufor as i32),
            })
            .await,
    )
    .into_inner();
    assert_eq!(
        blufor
            .locations
            .iter()
            .map(|l| l.id.as_str())
            .collect::<Vec<_>>(),
        vec!["l1"]
    );

    let all = expect(
        locations
            .list_locations(ListLocationsRequest { side: None })
            .await,
    )
    .into_inner();
    assert_eq!(all.locations.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_simulation_info_and_subscribe_updates() {
    let (handle, _rx) = spawn_server(Duration::from_secs(5));
    handle.state().set_simulation_info(SimulationInfo {
        geo_reference: Some(expect(TransverseMercator::new(33.0, 0.9996, -1.0, -2.0))),
        ..simulation_info()
    });

    let mut simulation =
        expect(SimulationServiceClient::connect(endpoint(handle.local_addr())).await);

    let info = expect(
        simulation
            .get_simulation_info(GetSimulationInfoRequest {})
            .await,
    )
    .into_inner();
    let info = expect_some(info.info);
    assert_eq!(info.world_name, "Caucasus");
    assert_eq!(info.engine, "dcs");
    // An older client reads only the size, a newer one the bounds.
    assert_eq!(
        info.world_size,
        Some(proto::WorldSize {
            x_meters: 300.0,
            y_meters: 500.0,
        })
    );
    assert_eq!(
        info.world_bounds,
        Some(proto::WorldBounds {
            min_x_meters: -100.0,
            min_y_meters: -400.0,
            max_x_meters: 200.0,
            max_y_meters: 100.0,
        })
    );
    assert_eq!(
        info.geo_reference.and_then(|geo| geo.projection),
        Some(proto::geo_reference::Projection::TransverseMercator(
            proto::TransverseMercator {
                central_meridian_degrees: 33.0,
                scale_factor: 0.9996,
                false_easting_meters: -1.0,
                false_northing_meters: -2.0,
            }
        ))
    );

    handle.state().set_simulation_state(SimulationStateUpdate {
        simulation_time: 1,
        ..Default::default()
    });
    let mut stream = expect(
        simulation
            .subscribe_simulation_updates(SubscribeSimulationUpdatesRequest {})
            .await,
    )
    .into_inner();

    let snapshot = expect(expect_some(stream.next().await));
    assert_eq!(snapshot.state.map(|s| s.simulation_time), Some(1));

    handle.state().set_simulation_state(SimulationStateUpdate {
        simulation_time: 2,
        ..Default::default()
    });
    let update = expect(expect_some(stream.next().await));
    assert_eq!(update.state.map(|s| s.simulation_time), Some(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_command_acked_returns_success() {
    let (handle, mut rx) = spawn_server(Duration::from_secs(5));
    handle.state().upsert_group(a_group("g1", Side::Blufor));

    let mut commands = expect(CommandServiceClient::connect(endpoint(handle.local_addr())).await);
    let request = move_request("g1");

    let dispatcher = handle.dispatcher().clone();
    let call = tokio::spawn(async move { commands.send_command(request).await });

    let (id, dispatched) = expect_some(rx.recv().await);
    assert_eq!(dispatched.group_id().as_str(), "g1");
    assert!(dispatcher.complete(id, minerva_server::CommandOutcome::Success));

    let response = expect(expect(call.await)).into_inner();
    assert_eq!(response.result, CommandResult::Success as i32);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_command_without_ack_times_out() {
    let (handle, _rx) = spawn_server(Duration::from_millis(100));
    handle.state().upsert_group(a_group("g1", Side::Blufor));

    let mut commands = expect(CommandServiceClient::connect(endpoint(handle.local_addr())).await);
    let request = move_request("g1");

    let response = expect(commands.send_command(request).await).into_inner();
    assert_eq!(response.result, CommandResult::Failure as i32);
    assert_eq!(response.reason, "timeout: outcome unknown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_command_unknown_group_fails_without_dispatch() {
    let (handle, mut rx) = spawn_server(Duration::from_secs(5));

    let mut commands = expect(CommandServiceClient::connect(endpoint(handle.local_addr())).await);
    let request = move_request("no-such-group");

    let response = expect(commands.send_command(request).await).into_inner();
    assert_eq!(response.result, CommandResult::Failure as i32);
    assert!(
        rx.try_recv().is_err(),
        "unknown group must not be dispatched to the sink"
    );
}

/// A command the server refuses itself must carry its reason to the client and
/// never reach the engine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_command_with_an_unresolvable_reference_fails_without_dispatch() {
    let (handle, mut rx) = spawn_server(Duration::from_secs(5));
    handle.state().upsert_group(a_group("g1", Side::Blufor));

    let mut commands = expect(CommandServiceClient::connect(endpoint(handle.local_addr())).await);
    let cases = [
        (defend_request("g1", "z9"), "unknown zone z9"),
        (support_request("g1", "g9"), "unknown supported group g9"),
        (stop_request("g9"), "unknown group g9"),
    ];
    for (request, reason) in cases {
        let response = expect(commands.send_command(request).await).into_inner();
        assert_eq!(response.result, CommandResult::Failure as i32);
        assert_eq!(response.reason, reason);
    }
    assert!(rx.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_command_defend_without_an_area_is_an_invalid_argument() {
    let (handle, _rx) = spawn_server(Duration::from_secs(5));

    let mut commands = expect(CommandServiceClient::connect(endpoint(handle.local_addr())).await);
    match commands.send_command(defend_request("g1", "")).await {
        Err(status) => assert_eq!(status.code(), tonic::Code::InvalidArgument),
        Ok(response) => panic!("expected INVALID_ARGUMENT, got {response:?}"),
    }
}

/// The transport carries NaN fine, so the server is the first to object.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_command_with_non_finite_coordinates_is_an_invalid_argument() {
    let (handle, mut rx) = spawn_server(Duration::from_secs(5));
    handle.state().upsert_group(a_group("g1", Side::Blufor));

    let mut commands = expect(CommandServiceClient::connect(endpoint(handle.local_addr())).await);
    let request = SendCommandRequest {
        command: Some(CommandOneof::Move(MoveCommand {
            position: Some(CommandTarget {
                x: f64::NAN,
                y: 0.0,
                z: None,
            }),
            group_id: "g1".to_string(),
        })),
    };
    match commands.send_command(request).await {
        Err(status) => assert_eq!(status.code(), tonic::Code::InvalidArgument),
        Ok(response) => panic!("expected INVALID_ARGUMENT, got {response:?}"),
    }
    assert!(rx.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn defend_support_and_stop_reach_the_sink_resolved() {
    let (handle, mut rx) = spawn_server(Duration::from_secs(5));
    handle.state().upsert_group(a_group("g1", Side::Blufor));
    handle.state().upsert_group(a_group("g2", Side::Blufor));
    handle.state().set_locations(vec![Location {
        id: "z1".to_string(),
        position: Some(Position {
            x: 10.0,
            y: 20.0,
            z: 30.0,
        }),
        ..Default::default()
    }]);

    let commands = expect(CommandServiceClient::connect(endpoint(handle.local_addr())).await);
    let cases = [
        (
            defend_request("g1", "z1"),
            Command::DefendZone {
                group_id: GroupId::from("g1"),
                position: expect_some(Target::new(10.0, 20.0, None)),
            },
        ),
        (
            support_request("g1", "g2"),
            Command::Support {
                supporter_group_id: GroupId::from("g1"),
                supported_group_id: GroupId::from("g2"),
                support_type: "medical".to_string(),
            },
        ),
        (
            stop_request("g1"),
            Command::Stop {
                group_id: GroupId::from("g1"),
            },
        ),
    ];
    for (request, expected) in cases {
        let mut client = commands.clone();
        let call = tokio::spawn(async move { client.send_command(request).await });
        let (id, dispatched) = expect_some(rx.recv().await);
        assert_eq!(dispatched, expected);
        assert!(
            handle
                .dispatcher()
                .complete(id, minerva_server::CommandOutcome::Success)
        );
        let response = expect(expect(call.await)).into_inner();
        assert_eq!(response.result, CommandResult::Success as i32);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_command_unsupported_kind_fails_without_dispatch() {
    let (handle, mut rx) = spawn_server_supporting(Duration::from_secs(5), &[CommandKind::Move]);
    handle.state().upsert_group(a_group("g1", Side::Blufor));

    let mut commands = expect(CommandServiceClient::connect(endpoint(handle.local_addr())).await);
    let response = expect(commands.send_command(patrol_request("g1")).await).into_inner();

    assert_eq!(response.result, CommandResult::Failure as i32);
    assert_eq!(response.reason, "not supported");
    assert!(
        rx.try_recv().is_err(),
        "an unsupported kind must not be dispatched to the sink"
    );
}

/// The contract promises "not supported" for any command outside the
/// advertised set, so a client probing with a made-up group still learns
/// the real reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_command_unsupported_kind_is_reported_before_an_unknown_group() {
    let (handle, mut rx) = spawn_server_supporting(Duration::from_secs(5), &[CommandKind::Move]);

    let mut commands = expect(CommandServiceClient::connect(endpoint(handle.local_addr())).await);
    let response =
        expect(commands.send_command(patrol_request("no-such-group")).await).into_inner();

    assert_eq!(response.result, CommandResult::Failure as i32);
    assert_eq!(response.reason, "not supported");
    assert!(rx.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_command_supported_kind_still_dispatches() {
    let (handle, mut rx) = spawn_server_supporting(Duration::from_secs(5), &[CommandKind::Move]);
    handle.state().upsert_group(a_group("g1", Side::Blufor));

    let mut commands = expect(CommandServiceClient::connect(endpoint(handle.local_addr())).await);
    let dispatcher = handle.dispatcher().clone();
    let request = move_request("g1");
    let call = tokio::spawn(async move { commands.send_command(request).await });

    let (id, dispatched) = expect_some(rx.recv().await);
    assert_eq!(dispatched.kind(), CommandKind::Move);
    assert!(dispatcher.complete(id, minerva_server::CommandOutcome::Success));

    let response = expect(expect(call.await)).into_inner();
    assert_eq!(response.result, CommandResult::Success as i32);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simulation_info_reports_the_supported_commands() {
    // Listed out of order and with a repeat: the wire list is sorted and
    // unique so clients can compare it without normalising.
    let (handle, _rx) = spawn_server_supporting(
        Duration::from_secs(5),
        &[CommandKind::Patrol, CommandKind::Move, CommandKind::Patrol],
    );
    handle.state().set_simulation_info(simulation_info());

    assert_eq!(
        supported_commands_of(&handle).await,
        vec![
            minerva_server::proto::CommandKind::Move as i32,
            minerva_server::proto::CommandKind::Patrol as i32,
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simulation_info_reports_no_commands_when_the_sink_supports_none() {
    let (handle, _rx) = spawn_server_supporting(Duration::from_secs(5), &[]);
    handle.state().set_simulation_info(simulation_info());

    assert!(supported_commands_of(&handle).await.is_empty());
}
