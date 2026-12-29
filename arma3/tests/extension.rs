//! Exercises the extension the way Arma does: through `arma_rs`'s testing
//! harness (string-marshalled calls), plus a real tonic client against the
//! server `start` actually spins up.

use std::fmt::Debug;
use std::time::Duration;

use arma_rs::Value;
use minerva_server::proto::command_service_client::CommandServiceClient;
use minerva_server::proto::group_service_client::GroupServiceClient;
use minerva_server::proto::location_service_client::LocationServiceClient;
use minerva_server::proto::send_command_request::Command as CommandOneof;
use minerva_server::proto::simulation_service_client::SimulationServiceClient;
use minerva_server::proto::unit_service_client::UnitServiceClient;
use minerva_server::proto::{
    Capability, CommandKind, CommandResult, CommandTarget, DefendZoneCommand,
    GetSimulationInfoRequest, GetUnitRequest, ListGroupsRequest, ListLocationsRequest,
    ListUnitsRequest, Location, MoveCommand, PatrolCommand, Position, SearchAndDestroyCommand,
    SendCommandRequest, StopCommand, SubscribeGroupUpdatesRequest,
    SubscribeSimulationUpdatesRequest, SupportCommand, WaypointType,
};
use tokio_stream::StreamExt;

/// The extension with metrics on any free port: tests run side by side, and the
/// default one may be in use.
fn extension() -> arma_rs::Extension {
    minerva::extension(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
}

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

/// Wraps `s` the way a real `callExtension` call would: string arguments
/// arrive quoted (`FromArma::from_arma` for `String` strips one layer of
/// quoting), everything else (numbers, arrays, bools) is fine unquoted.
fn quoted(s: &str) -> String {
    format!("\"{s}\"")
}

/// A `group:upsert` unit tuple literal, the shape `fnc_pushGroup.sqf` builds
/// per tracked unit: `[id, kind, type, posASL, dir, velocity, damage]`. No
/// `group_id` -- the server fills that in from the containing group.
#[allow(clippy::too_many_arguments)]
fn unit_literal(
    id: &str,
    kind: &str,
    unit_type: &str,
    pos_asl: [f64; 3],
    dir: f32,
    velocity: [f32; 3],
    damage: f32,
) -> String {
    format!(
        "[{},{},{},[{},{},{}],{dir},[{},{},{}],{damage}]",
        quoted(id),
        quoted(kind),
        quoted(unit_type),
        pos_asl[0],
        pos_asl[1],
        pos_asl[2],
        velocity[0],
        velocity[1],
        velocity[2],
    )
}

fn units_literal(units: &[String]) -> String {
    format!("[{}]", units.join(","))
}

/// A full `group:upsert` call's args: id, side, name, not player-controlled,
/// readiness (full), not supporting, current waypoint 1 (past the end of an
/// empty route, i.e. idle), no waypoints, and `units` (pass `"[]"` for none).
fn group_upsert_args(id: &str, side: &str, units: &str) -> Vec<String> {
    vec![
        quoted(id),
        quoted(side),
        quoted("Alpha 1-1"),
        "false".to_string(),
        "[1,1,1]".to_string(),
        "false".to_string(),
        "1".to_string(),
        "[]".to_string(),
        units.to_string(),
    ]
}

#[test]
fn start_is_idempotent() {
    let extension = extension().testing();
    let (addr1, code1) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code1, 0);
    let (addr2, code2) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code2, 0);
    assert_eq!(
        addr1, addr2,
        "start must return the same address once already running"
    );
}

#[test]
fn start_rejects_invalid_address() {
    let extension = extension().testing();
    let (result, code) = extension.call("start", Some(vec![quoted("not-an-address")]));
    assert_ne!(code, 0);
    assert!(result.contains("invalid address"), "{result}");
}

#[test]
fn stop_reports_whether_running() {
    let extension = extension().testing();
    let (result, code) = extension.call("stop", None);
    assert_eq!(code, 0);
    assert_eq!(result, "false");

    let (_, start_code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(start_code, 0);

    let (result, code) = extension.call("stop", None);
    assert_eq!(code, 0);
    assert_eq!(result, "true");
}

#[test]
fn reset_reports_whether_running() {
    let extension = extension().testing();
    let (result, code) = extension.call("reset", None);
    assert_eq!(code, 0);
    assert_eq!(result, "false");

    let (_, start_code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(start_code, 0);

    let (result, code) = extension.call("reset", None);
    assert_eq!(code, 0);
    assert_eq!(result, "true");
}

#[test]
fn commands_fail_before_start() {
    let extension = extension().testing();
    let (result, code) =
        extension.call("group:upsert", Some(group_upsert_args("g1", "WEST", "[]")));
    assert_ne!(code, 0);
    assert!(result.contains("not started"), "{result}");
}

#[test]
fn group_upsert_rejects_wrong_arg_count() {
    let extension = extension().testing();
    let (_, start_code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(start_code, 0);
    let (_, code) = extension.call("group:upsert", Some(vec![quoted("g1")]));
    assert_ne!(code, 0);
}

#[test]
fn group_upsert_rejects_unknown_side() {
    let extension = extension().testing();
    let (_, start_code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(start_code, 0);
    let (result, code) =
        extension.call("group:upsert", Some(group_upsert_args("g1", "LOGIC", "[]")));
    assert_ne!(code, 0);
    assert!(result.contains("unknown side"), "{result}");
}

/// What `fnc_pushGroup.sqf` once sent for every id: `[x] call BIS_fnc_netId`
/// returns nil, which SQF serializes as an unquoted `any`. Debug builds of
/// `arma-rs` (which `cargo test` is) parse that as the string "any", release
/// builds fail to parse it, so only the quoted form behaves the same in both.
const NIL_ID: &str = "any";

#[test]
fn group_upsert_rejects_nil_and_empty_group_id() {
    let extension = extension().testing();
    let (_, start_code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(start_code, 0);
    for bad in [NIL_ID, ""] {
        let (result, code) =
            extension.call("group:upsert", Some(group_upsert_args(bad, "WEST", "[]")));
        assert_ne!(code, 0, "{bad:?}");
        assert!(result.contains("invalid group id"), "{result}");
    }
}

#[test]
fn group_upsert_rejects_unquoted_nil_group_id() {
    // The exact bytes SQF sent. Rejected by the id check in a debug build and
    // by arma-rs's own parsing in a release one, so only the code is asserted.
    let extension = extension().testing();
    let (_, start_code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(start_code, 0);
    let mut args = group_upsert_args("g1", "WEST", "[]");
    args[0] = NIL_ID.to_string();
    let (_, code) = extension.call("group:upsert", Some(args));
    assert_ne!(code, 0);
}

#[test]
fn group_upsert_rejects_nil_unit_id_without_adding_the_group() {
    let extension = extension().testing();
    let (_, start_code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(start_code, 0);
    let units = units_literal(&[
        unit_literal(
            "u1",
            "INFANTRY",
            "B_Soldier_F",
            [0.0; 3],
            0.0,
            [0.0; 3],
            0.0,
        ),
        unit_literal(
            NIL_ID,
            "INFANTRY",
            "B_Soldier_F",
            [0.0; 3],
            0.0,
            [0.0; 3],
            0.0,
        ),
    ]);
    let (result, code) = extension.call(
        "group:upsert",
        Some(group_upsert_args("g1", "WEST", &units)),
    );
    assert_ne!(code, 0);
    assert!(result.contains("invalid unit id"), "{result}");
    // One good unit and a bad one: the whole call is refused, not applied up
    // to the bad unit.
    let (removed, code) = extension.call("group:remove", Some(vec![quoted("g1")]));
    assert_eq!(code, 0);
    assert_eq!(removed, "false");
}

#[test]
fn removes_reject_nil_and_empty_ids() {
    let extension = extension().testing();
    let (_, start_code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(start_code, 0);
    for (command, kind) in [("group:remove", "group"), ("unit:remove", "unit")] {
        for bad in [NIL_ID, ""] {
            let (result, code) = extension.call(command, Some(vec![quoted(bad)]));
            assert_ne!(code, 0, "{command} {bad:?}");
            assert!(result.contains(&format!("invalid {kind} id")), "{result}");
        }
    }
}

#[test]
fn group_upsert_then_remove_happy_path() {
    let extension = extension().testing();
    let (_, start_code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(start_code, 0);
    let (_, upsert_code) =
        extension.call("group:upsert", Some(group_upsert_args("g1", "WEST", "[]")));
    assert_eq!(upsert_code, 0);

    let (removed, remove_code) = extension.call("group:remove", Some(vec![quoted("g1")]));
    assert_eq!(remove_code, 0);
    assert_eq!(removed, "true");

    let (removed_again, remove_code) = extension.call("group:remove", Some(vec![quoted("g1")]));
    assert_eq!(remove_code, 0);
    assert_eq!(removed_again, "false");
}

#[test]
fn command_ack_unknown_id_returns_false() {
    let extension = extension().testing();
    let (_, start_code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(start_code, 0);
    let (result, code) = extension.call(
        "command:ack",
        Some(vec![quoted("9999"), "true".to_string(), quoted("")]),
    );
    assert_eq!(code, 0);
    assert_eq!(result, "false");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_upsert_with_units_is_visible_via_grpc() {
    let extension = extension().testing();
    let (bound, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);

    let units = units_literal(&[
        unit_literal(
            "u1",
            "INFANTRY",
            "B_Soldier_F",
            [100.0, 200.0, 300.0],
            45.0,
            [1.0, 2.0, 3.0],
            0.25,
        ),
        unit_literal(
            "u2",
            "INFANTRY",
            "B_Soldier_F",
            [101.0, 201.0, 301.0],
            90.0,
            [0.0, 0.0, 0.0],
            0.0,
        ),
    ]);
    let (_, code) = extension.call(
        "group:upsert",
        Some(group_upsert_args("g1", "WEST", &units)),
    );
    assert_eq!(code, 0);

    // Visible embedded in the group...
    let mut groups = expect(GroupServiceClient::connect(format!("http://{bound}")).await);
    let listed = expect(groups.list_groups(ListGroupsRequest { side: None }).await).into_inner();
    assert_eq!(listed.groups.len(), 1);
    assert_eq!(
        listed.groups[0]
            .units
            .iter()
            .map(|u| u.id.as_str())
            .collect::<Vec<_>>(),
        vec!["u1", "u2"]
    );

    // ...and, since the server fills group_id from the containing group
    // regardless of what a unit arrived with, via UnitService too.
    let mut unit_client = expect(UnitServiceClient::connect(format!("http://{bound}")).await);
    let response = expect(
        unit_client
            .get_unit(GetUnitRequest {
                id: "u1".to_string(),
            })
            .await,
    )
    .into_inner();
    let unit = expect_some(response.unit);
    assert_eq!(unit.group_id, "g1");
    let position = expect_some(unit.state.and_then(|s| s.position));
    assert_eq!((position.x, position.y, position.z), (100.0, 200.0, 300.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_upsert_reports_name_player_control_and_waypoints() {
    let extension = extension().testing();
    let (bound, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);

    // A mission can put anything in a group's name. SQF doubles embedded
    // quotes; the bracket and comma must not be taken for array syntax.
    let mut args = group_upsert_args("g1", "WEST", "[]");
    args[2] = r#""Alpha ""One"", [HQ""#.to_string();
    args[3] = "true".to_string();
    // What the addon sends for a looped patrol of two points that is on its
    // way to the second: both must still be reported.
    args[6] = "2".to_string();
    args[7] = r#"[["MOVE",[1,2,3]],["MOVE",[4,5,6]],["CYCLE",[1,2,3]]]"#.to_string();
    let (result, code) = extension.call("group:upsert", Some(args));
    assert_eq!(code, 0, "{result}");

    let mut groups = expect(GroupServiceClient::connect(format!("http://{bound}")).await);
    let listed = expect(groups.list_groups(ListGroupsRequest { side: None }).await).into_inner();
    let group = expect_some(listed.groups.into_iter().next());
    assert_eq!(group.name, r#"Alpha "One", [HQ"#);
    assert!(group.player_controlled);
    assert!(group.has_task);
    assert_eq!(
        group
            .waypoints
            .iter()
            .map(|waypoint| (waypoint.r#type(), waypoint.position.map(|p| p.x)))
            .collect::<Vec<_>>(),
        vec![
            (WaypointType::Move, Some(1.0)),
            (WaypointType::Move, Some(4.0)),
        ]
    );
}

/// The route fields as SQF sends them, and what a client then sees.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_upsert_reports_only_orders_still_to_carry_out() {
    let extension = extension().testing();
    let (bound, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);
    let mut groups = expect(GroupServiceClient::connect(format!("http://{bound}")).await);

    let route = r#"[["MOVE",[1,2,3]],["SAD",[4,5,6]]]"#;
    // (supporting, current waypoint, waypoints) -> (has_task, reported x).
    let cases = [
        ("false", "1", route, true, vec![1.0, 4.0]),
        ("false", "2", route, true, vec![4.0]),
        ("false", "3", route, false, vec![]),
        ("true", "3", route, true, vec![]),
        ("false", "1", r#"[["STOP",[7,8,9]]]"#, false, vec![]),
    ];
    for (supporting, current, waypoints, has_task, reported) in cases {
        let mut args = group_upsert_args("g1", "WEST", "[]");
        args[5] = supporting.to_string();
        args[6] = current.to_string();
        args[7] = waypoints.to_string();
        let (result, code) = extension.call("group:upsert", Some(args));
        assert_eq!(code, 0, "{result}");

        let listed = expect(groups.list_groups(ListGroupsRequest { side: None }).await);
        let group = expect_some(listed.into_inner().groups.into_iter().next());
        let xs: Vec<f64> = group
            .waypoints
            .iter()
            .filter_map(|waypoint| waypoint.position.map(|p| p.x))
            .collect();
        assert_eq!(
            (group.has_task, xs),
            (has_task, reported),
            "supporting {supporting}, current {current}, {waypoints}"
        );
    }
}

/// Calls `followers:step` the way `fnc_updateRouteWatches.sqf` does.
fn followers_step(
    extension: &arma_rs::testing::Extension,
    is_route_done: &str,
    followers: &str,
) -> (String, i32) {
    let args = ["5.01", is_route_done, "[9000.5,1000]", followers].map(str::to_string);
    extension.call("followers:step", Some(args.to_vec()))
}

/// `[action, number, moved meters, ways, memory]`
type Answer = (String, u32, f64, Value, Value);

/// Plays the addon's part: feeds the memory in each answer into the next call.
/// The server is not started: this needs none.
#[test]
fn followers_step_kicks_a_stalled_vehicle_and_hands_it_back() {
    let extension = extension().testing();
    let mut memory = "[]".to_string();
    let mut actions = Vec::new();
    for step in 1..=13 {
        let followers = format!("[[[1000.1,1000],{memory}]]");
        let (answer, code) = followers_step(&extension, "true", &followers);
        assert_eq!(code, 0, "{answer}");
        let (is_over, mut answers): (bool, Vec<Answer>) =
            expect(arma_rs::FromArma::from_arma(answer));
        assert!(!is_over);
        assert_eq!(answers.len(), 1);
        let (action, number, _, _, next) = answers.remove(0);
        if action != "none" {
            actions.push((step, action, number));
        }
        memory = next.to_string();
    }
    assert_eq!(
        actions,
        vec![(9, "kick".to_string(), 1), (13, "hand_back".to_string(), 1)]
    );
}

/// The text the addon feeds to `parseSimpleArray`.
#[test]
fn followers_step_answers_with_an_sqf_array() {
    let extension = extension().testing();
    for (is_route_done, followers, expected) in [
        ("true", "[]", "[true,[]]"),
        ("false", "[]", "[false,[]]"),
        (
            "true",
            r#"[[[1000.1,1000],[]],[[1,2],["given_up"]],[[1025.1,1000],["kicked",[[1000.1,1000],5,2]]]]"#,
            // The first one is new, and has stood still for this step already.
            r#"[false,[["none",0,0,[],["watching",[1000.1,1000],5,[]]],["none",0,0,[],["given_up"]],["hand_back",2,25,[],["watching",[1025.1,1000],0,[[1000.1,1000],10,2]]]]]"#,
        ),
        (
            "false",
            r#"[[[1000.1,1000],["watching",[1000.1,1000],40,[]]],[[1000.1,1000],["watching",[1000.1,1000],40,[[1000.1,1000],60,1]]]]"#,
            r#"[false,[["kick",1,0,[["toward",0,50]],["kicked",[[1000.1,1000],0,1]]],["kick",2,0,[["back",180,50],["left",-90,50],["right",90,50]],["kicked",[[1000.1,1000],0,2]]]]]"#,
        ),
    ] {
        assert_eq!(
            followers_step(&extension, is_route_done, followers),
            (expected.to_string(), 0),
            "{followers}"
        );
    }
}

/// Arma hands the extension a buffer of about 10 kB for the answer, and an
/// answer that does not fit is an error.
#[test]
fn followers_step_answer_fits_the_buffer_for_a_very_large_group() {
    let extension = extension().testing();
    for (action, follower) in [
        // The kick with the most points to choose from.
        (
            "kick",
            r#"[[30000.1,30000.1],["watching",[30000.1,30000.1],10000.1,[[30000.1,30000.1],10000.1,1]]]"#,
        ),
        // The longest memory to go with an action.
        (
            "hand_back",
            r#"[[30000.1,30000.1],["kicked",[[20000.1,20000.1],10000.1,5]]]"#,
        ),
    ] {
        let followers = format!("[{}]", vec![follower; 80].join(","));
        let (answer, code) = followers_step(&extension, "false", &followers);
        assert_eq!(code, 0);
        assert_eq!(answer.matches(&quoted(action)).count(), 80, "{answer}");
        assert!(answer.len() < 9000, "{action}: {}", answer.len());
    }
}

#[test]
fn followers_step_rejects_a_malformed_memory() {
    let extension = extension().testing();
    let (answer, code) = followers_step(&extension, "false", r#"[[[1,2],["asleep"]]]"#);
    assert_eq!(code, 9);
    assert!(answer.contains("malformed follower memory"), "{answer}");
}

/// The addon removes a group whose last member died and upserts it again if it
/// regains one: a client must see it go, get a clear refusal, and see it return.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removed_group_refuses_commands_and_can_reappear() {
    let extension = extension().testing();
    let (bound, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);
    let mut groups = expect(GroupServiceClient::connect(format!("http://{bound}")).await);
    let mut commands = expect(CommandServiceClient::connect(format!("http://{bound}")).await);
    let upsert = || extension.call("group:upsert", Some(group_upsert_args("g1", "WEST", "[]")));

    assert_eq!(upsert().1, 0);
    let (removed, code) = extension.call("group:remove", Some(vec![quoted("g1")]));
    assert_eq!((removed.as_str(), code), ("true", 0));
    let listed = expect(groups.list_groups(ListGroupsRequest { side: None }).await).into_inner();
    assert!(listed.groups.is_empty());
    let (request, _) = request_and_payload(CommandKind::Stop);
    let response = expect(commands.send_command(request).await).into_inner();
    assert_eq!(response.result, CommandResult::Failure as i32);
    assert!(
        response.reason.contains("unknown group"),
        "{}",
        response.reason
    );

    assert_eq!(upsert().1, 0);
    let listed = expect(groups.list_groups(ListGroupsRequest { side: None }).await).into_inner();
    assert_eq!(listed.groups.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sim_locations_replaces_the_list_visible_via_grpc() {
    let extension = extension().testing();
    let (bound, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);

    let mut client = expect(LocationServiceClient::connect(format!("http://{bound}")).await);
    let calls = [
        r#"[["Old","NameCity","Gone after the next call",[0,0,0]]]"#,
        r#"[["Kavala","NameCityCapital","Kavala, ""West""",[3600.5,13100,8.25]],["airfield:main","Airport","Airfield",[14600,16700,17]]]"#,
    ];
    for literal in calls {
        let (result, code) = extension.call("sim:locations", Some(vec![literal.to_string()]));
        assert_eq!(code, 0, "{result}");
    }

    let listed = expect(
        client
            .list_locations(ListLocationsRequest { side: None })
            .await,
    )
    .into_inner();
    assert_eq!(
        listed.locations,
        vec![
            Location {
                id: "Kavala".to_string(),
                name: r#"Kavala, "West""#.to_string(),
                position: Some(Position {
                    x: 3600.5,
                    y: 13100.0,
                    z: 8.25,
                }),
                ..Default::default()
            },
            Location {
                id: "airfield:main".to_string(),
                name: "Airfield".to_string(),
                capabilities: vec![Capability::Airport as i32],
                position: Some(Position {
                    x: 14600.0,
                    y: 16700.0,
                    z: 17.0,
                }),
                ..Default::default()
            },
        ]
    );
}

#[test]
fn sim_locations_rejects_bad_input() {
    let extension = extension().testing();
    let (result, code) = extension.call("sim:locations", Some(vec!["[]".to_string()]));
    assert_ne!(code, 0);
    assert!(result.contains("not started"), "{result}");

    let (_, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);
    let (_, code) = extension.call("sim:locations", Some(vec!["[]".to_string()]));
    assert_eq!(code, 0, "a map without locations is not an error");
    for bad in [
        r#"[["","NameCity","No id",[0,0,0]]]"#,
        r#"[["any","NameCity","Nil id",[0,0,0]]]"#,
        // A position without a height, as the map config has it.
        r#"[["Kavala","NameCity","Kavala",[1,2]]]"#,
    ] {
        let (_, code) = extension.call("sim:locations", Some(vec![bad.to_string()]));
        assert_ne!(code, 0, "{bad}");
    }
}

/// Only a release build of `arma-rs` refuses an unquoted string, which is what
/// a nil arrives as, so this runs under `cargo test --release` alone.
#[cfg(not(debug_assertions))]
#[test]
fn unquoted_strings_are_refused_in_release() {
    let extension = extension().testing();
    let (_, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);

    let mut args = group_upsert_args("g1", "WEST", "[]");
    args[2] = NIL_ID.to_string();
    let (_, code) = extension.call("group:upsert", Some(args));
    // 3N: argument N+1 could not be parsed.
    assert_eq!(code, 32);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_upsert_repeated_unchanged_call_emits_nothing() {
    let extension = extension().testing();
    let (bound, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);

    let units = units_literal(&[unit_literal(
        "u1",
        "INFANTRY",
        "B_Soldier_F",
        [0.0, 0.0, 0.0],
        0.0,
        [0.0, 0.0, 0.0],
        0.0,
    )]);
    let (_, code) = extension.call(
        "group:upsert",
        Some(group_upsert_args("g1", "WEST", &units)),
    );
    assert_eq!(code, 0);

    let mut groups = expect(GroupServiceClient::connect(format!("http://{bound}")).await);
    let mut stream = expect(
        groups
            .subscribe_group_updates(SubscribeGroupUpdatesRequest { side: None })
            .await,
    )
    .into_inner();
    // Drain the snapshot from the upsert above.
    expect(expect_some(stream.next().await));

    // The exact same call again (same group fields, same unit state): its
    // joined value is unchanged, so this must not re-broadcast. A second,
    // genuinely different upsert afterward proves the stream is still
    // live and would have delivered the repeat if it were going to.
    let (_, code) = extension.call(
        "group:upsert",
        Some(group_upsert_args("g1", "WEST", &units)),
    );
    assert_eq!(code, 0);
    let (_, code) = extension.call("group:remove", Some(vec![quoted("g1")]));
    assert_eq!(code, 0);

    let next = expect(expect_some(stream.next().await));
    use minerva_server::proto::subscribe_group_updates_response::Event;
    assert!(
        matches!(next.event, Some(Event::RemovedId(_))),
        "expected the repeat to be skipped and the removal to arrive next, got {next:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_upsert_moves_a_unit_between_groups() {
    let extension = extension().testing();
    let (bound, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);

    let unit = unit_literal(
        "u1",
        "INFANTRY",
        "B_Soldier_F",
        [0.0, 0.0, 0.0],
        0.0,
        [0.0, 0.0, 0.0],
        0.0,
    );
    let (_, code) = extension.call(
        "group:upsert",
        Some(group_upsert_args(
            "g1",
            "WEST",
            &units_literal(std::slice::from_ref(&unit)),
        )),
    );
    assert_eq!(code, 0);
    // g1 pushes an empty unit list (as it would once u1 boards a vehicle
    // owned by a different group) while g2 picks u1 up in the same tick.
    let (_, code) = extension.call("group:upsert", Some(group_upsert_args("g1", "WEST", "[]")));
    assert_eq!(code, 0);
    let (_, code) = extension.call(
        "group:upsert",
        Some(group_upsert_args("g2", "WEST", &units_literal(&[unit]))),
    );
    assert_eq!(code, 0);

    let mut unit_client = expect(UnitServiceClient::connect(format!("http://{bound}")).await);
    let g1_units = expect(
        unit_client
            .list_units(ListUnitsRequest {
                side: None,
                group_id: Some("g1".to_string()),
            })
            .await,
    )
    .into_inner();
    assert_eq!(g1_units.units.len(), 0);

    let g2_units = expect(
        unit_client
            .list_units(ListUnitsRequest {
                side: None,
                group_id: Some("g2".to_string()),
            })
            .await,
    )
    .into_inner();
    assert_eq!(
        g2_units
            .units
            .iter()
            .map(|u| u.id.as_str())
            .collect::<Vec<_>>(),
        vec!["u1"]
    );
}

/// Regression test for a real bug: `wind` (passed by `fnc_schedulePush`) is a
/// 3-element `[x, y, z]` vector, not 2 -- `cmd_sim_state`'s param type used
/// to require exactly 2, so every real `sim:state` call failed arg parsing
/// and simulation state was never updated.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sim_info_and_state_are_visible_via_grpc() {
    let extension = extension().testing();
    let (bound, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);

    let (_, code) = extension.call(
        "sim:info",
        Some(vec![
            quoted("Altis"),
            "[15360,10240]".to_string(),
            "[]".to_string(),
            "[2026,1,1,0,0]".to_string(),
        ]),
    );
    assert_eq!(code, 0);

    // wind = [3, 4, 0] -> speed = hypot(3, 4) = 5.
    let (_, code) = extension.call(
        "sim:state",
        Some(vec![
            "[2026,1,1,0,5]".to_string(),
            "1".to_string(),
            "0.5".to_string(),
            "[3,4,0]".to_string(),
        ]),
    );
    assert_eq!(code, 0);

    let mut simulation = expect(SimulationServiceClient::connect(format!("http://{bound}")).await);

    let info = expect(
        simulation
            .get_simulation_info(GetSimulationInfoRequest {})
            .await,
    )
    .into_inner();
    let info = expect_some(info.info);
    assert_eq!(info.world_name, "Altis");
    assert_eq!(info.engine, "arma3");
    // Must stay in step with the `case` arms of `fnc_executeCommand.sqf`: this
    // list is what a UI trusts to decide which commands to offer.
    assert_eq!(
        info.supported_commands,
        vec![
            CommandKind::Move as i32,
            CommandKind::SearchAndDestroy as i32,
            CommandKind::DefendZone as i32,
            CommandKind::Patrol as i32,
            CommandKind::Support as i32,
            CommandKind::Stop as i32,
        ]
    );
    let world_size = expect_some(info.world_size);
    assert_eq!(
        (world_size.x_meters, world_size.y_meters),
        (15360.0, 10240.0)
    );
    let world_bounds = expect_some(info.world_bounds);
    assert_eq!(
        (
            world_bounds.min_x_meters,
            world_bounds.min_y_meters,
            world_bounds.max_x_meters,
            world_bounds.max_y_meters,
        ),
        (0.0, 0.0, 15360.0, 10240.0)
    );
    assert_eq!(info.geo_reference, None);

    let mut stream = expect(
        simulation
            .subscribe_simulation_updates(SubscribeSimulationUpdatesRequest {})
            .await,
    )
    .into_inner();
    let snapshot = expect(expect_some(stream.next().await));
    let weather = expect_some(expect_some(snapshot.state).weather);
    assert!((weather.wind_speed - 5.0).abs() < 1e-3);
}

/// A size that makes no sense must reach the SQF log as an error, not turn into
/// a world without an extent.
#[test]
fn sim_info_rejects_an_empty_world() {
    let extension = extension().testing();
    let (_, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);

    let (result, code) = extension.call(
        "sim:info",
        Some(vec![
            quoted("Altis"),
            "[0,0]".to_string(),
            "[]".to_string(),
            "[2026,1,1,0,0]".to_string(),
        ]),
    );
    assert_eq!(code, 9);
    assert!(result.contains("invalid world bounds"), "{result}");
}

/// Blocks until the sink's next `minerva`/`command` callback and returns its
/// payload, `[id, type, groupId, ...]`. Blocks this task/thread (not a spawned
/// client call); safe since `extension` never needs to cross a thread/task
/// boundary itself (crossbeam channels don't care).
fn next_command_callback(extension: &arma_rs::testing::Extension) -> Vec<Value> {
    let callback = extension.callback_handler::<_, Option<Value>, String>(
        |name, func, data| {
            if name == "minerva" && func == "command" {
                arma_rs::testing::Result::Ok(data)
            } else {
                arma_rs::testing::Result::Continue
            }
        },
        Duration::from_secs(5),
    );
    match callback {
        arma_rs::testing::Result::Ok(Some(Value::Array(items))) => items,
        other => panic!("unexpected callback result: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_command_acked_via_callback_and_ack() {
    let extension = extension().testing();
    let (bound, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);
    let (_, code) = extension.call("group:upsert", Some(group_upsert_args("g1", "WEST", "[]")));
    assert_eq!(code, 0);

    let mut commands = expect(CommandServiceClient::connect(format!("http://{bound}")).await);
    let request = SendCommandRequest {
        command: Some(CommandOneof::Move(MoveCommand {
            position: Some(CommandTarget {
                x: 1.0,
                y: 2.0,
                z: Some(3.0),
            }),
            group_id: "g1".to_string(),
        })),
    };
    let call = tokio::spawn(async move { commands.send_command(request).await });

    let items = next_command_callback(&extension);
    let id = match items.first() {
        Some(Value::String(s)) => s.clone(),
        other => panic!("expected string id as the first callback element, got {other:?}"),
    };
    let kind = match items.get(1) {
        Some(Value::String(s)) => s.clone(),
        other => panic!("expected string kind as the second callback element, got {other:?}"),
    };
    assert_eq!(kind, "move");

    let (_, ack_code) = extension.call(
        "command:ack",
        Some(vec![quoted(&id), "true".to_string(), quoted("")]),
    );
    assert_eq!(ack_code, 0);

    let response = expect(expect(call.await)).into_inner();
    assert_eq!(response.result, CommandResult::Success as i32);
}

/// A request for `kind` and the callback payload after the command id that
/// `ArmaCommandSink` must produce for it, `[type, groupId, ...]`. A supported
/// kind with no entry here fails the test, so the supported list cannot grow
/// without its payload being pinned down.
fn request_and_payload(kind: CommandKind) -> (SendCommandRequest, Vec<Value>) {
    let text = |s: &str| Value::String(s.to_string());
    let number = Value::Number;
    // A target's z travels as `[]` when absent and `[z]` when present.
    match kind {
        CommandKind::Move => (
            SendCommandRequest {
                command: Some(CommandOneof::Move(MoveCommand {
                    position: Some(CommandTarget {
                        x: 1.0,
                        y: 2.0,
                        z: Some(3.0),
                    }),
                    group_id: "g1".to_string(),
                })),
            },
            vec![
                text("move"),
                text("g1"),
                number(1.0),
                number(2.0),
                Value::Array(vec![number(3.0)]),
            ],
        ),
        CommandKind::SearchAndDestroy => (
            SendCommandRequest {
                command: Some(CommandOneof::SearchAndDestroy(SearchAndDestroyCommand {
                    position: Some(CommandTarget {
                        x: 4.0,
                        y: 5.0,
                        z: None,
                    }),
                    group_id: "g1".to_string(),
                })),
            },
            vec![
                text("search_and_destroy"),
                text("g1"),
                number(4.0),
                number(5.0),
                Value::Array(Vec::new()),
            ],
        ),
        CommandKind::Patrol => (
            SendCommandRequest {
                command: Some(CommandOneof::Patrol(PatrolCommand {
                    group_id: "g1".to_string(),
                    waypoints: vec![
                        CommandTarget {
                            x: 1.0,
                            y: 2.0,
                            z: None,
                        },
                        CommandTarget {
                            x: 3.0,
                            y: 4.0,
                            z: Some(5.0),
                        },
                    ],
                    r#loop: true,
                })),
            },
            vec![
                text("patrol"),
                text("g1"),
                Value::Boolean(true),
                number(1.0),
                number(2.0),
                Value::Array(Vec::new()),
                number(3.0),
                number(4.0),
                Value::Array(vec![number(5.0)]),
            ],
        ),
        // By zone id, to show SQF only ever gets the resolved position.
        CommandKind::DefendZone => (
            SendCommandRequest {
                command: Some(CommandOneof::DefendZone(DefendZoneCommand {
                    group_id: "g1".to_string(),
                    zone_id: "Kavala".to_string(),
                    position: None,
                })),
            },
            vec![
                text("defend_zone"),
                text("g1"),
                number(3600.0),
                number(13100.0),
                Value::Array(Vec::new()),
            ],
        ),
        CommandKind::Support => (
            SendCommandRequest {
                command: Some(CommandOneof::Support(SupportCommand {
                    supporter_group_id: "g1".to_string(),
                    supported_group_id: "g2".to_string(),
                    support_type: "medical".to_string(),
                })),
            },
            vec![text("support"), text("g1"), text("g2"), text("medical")],
        ),
        CommandKind::Stop => (
            SendCommandRequest {
                command: Some(CommandOneof::Stop(StopCommand {
                    group_id: "g1".to_string(),
                })),
            },
            vec![text("stop"), text("g1")],
        ),
        other => panic!("{other:?} is advertised as supported but has no payload test"),
    }
}

/// Ties the advertised list to what is dispatched: every kind the extension
/// says it supports must reach SQF as a callback of the shape
/// `fnc_executeCommand.sqf` decodes, and succeed once SQF acks it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_supported_kind_is_dispatched_to_sqf() {
    let extension = extension().testing();
    let (bound, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);
    let (_, code) = extension.call(
        "sim:info",
        Some(vec![
            quoted("Altis"),
            "[15360,10240]".to_string(),
            "[]".to_string(),
            "[2026,1,1,0,0]".to_string(),
        ]),
    );
    assert_eq!(code, 0);
    for id in ["g1", "g2"] {
        let (_, code) = extension.call("group:upsert", Some(group_upsert_args(id, "WEST", "[]")));
        assert_eq!(code, 0);
    }
    let (_, code) = extension.call(
        "sim:locations",
        Some(vec![
            r#"[["Kavala","NameCityCapital","Kavala",[3600,13100,8]]]"#.to_string(),
        ]),
    );
    assert_eq!(code, 0);

    let mut simulation = expect(SimulationServiceClient::connect(format!("http://{bound}")).await);
    let info = expect(
        simulation
            .get_simulation_info(GetSimulationInfoRequest {})
            .await,
    )
    .into_inner();
    let supported = expect_some(info.info).supported_commands;
    assert!(!supported.is_empty());

    let commands = expect(CommandServiceClient::connect(format!("http://{bound}")).await);
    for kind in supported {
        let kind = expect(CommandKind::try_from(kind));
        let (request, expected) = request_and_payload(kind);
        let mut client = commands.clone();
        let call = tokio::spawn(async move { client.send_command(request).await });

        let items = next_command_callback(&extension);
        let id = match items.first() {
            Some(Value::String(id)) => id.clone(),
            other => panic!("{kind:?}: expected a string id first, got {other:?}"),
        };
        assert_eq!(items[1..], expected[..], "{kind:?}: callback payload");

        let (_, ack_code) = extension.call(
            "command:ack",
            Some(vec![quoted(&id), "true".to_string(), quoted("")]),
        );
        assert_eq!(ack_code, 0);
        let response = expect(expect(call.await)).into_inner();
        assert_eq!(response.result, CommandResult::Success as i32, "{kind:?}");
    }
}

/// What a command that the server or SQF turns down looks like to a client.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_commands_fail_with_the_reason() {
    let extension = extension().testing();
    let (bound, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);
    for id in ["g1", "g2"] {
        let (_, code) = extension.call("group:upsert", Some(group_upsert_args(id, "WEST", "[]")));
        assert_eq!(code, 0);
    }

    let mut commands = expect(CommandServiceClient::connect(format!("http://{bound}")).await);
    let defend = SendCommandRequest {
        command: Some(CommandOneof::DefendZone(DefendZoneCommand {
            group_id: "g1".to_string(),
            zone_id: "z1".to_string(),
            position: None,
        })),
    };
    // No location was published, so the server refuses this without asking SQF.
    let response = expect(commands.send_command(defend).await).into_inner();
    assert_eq!(response.result, CommandResult::Failure as i32);
    assert_eq!(response.reason, "unknown zone z1");

    // Refused by SQF: the supported group died after its last push.
    let (request, _) = request_and_payload(CommandKind::Support);
    let call = tokio::spawn(async move { commands.send_command(request).await });
    let items = next_command_callback(&extension);
    let id = match items.first() {
        Some(Value::String(id)) => id.clone(),
        other => panic!("expected a string id first, got {other:?}"),
    };
    let (_, code) = extension.call(
        "command:ack",
        Some(vec![
            quoted(&id),
            "false".to_string(),
            quoted("supported group is gone"),
        ]),
    );
    assert_eq!(code, 0);
    let response = expect(expect(call.await)).into_inner();
    assert_eq!(response.result, CommandResult::Failure as i32);
    assert_eq!(response.reason, "supported group is gone");
}

/// Scrapes the address `metrics` returns.
fn scrape(extension: &arma_rs::testing::Extension) -> String {
    use std::io::{Read, Write};

    let (addr, code) = extension.call("metrics", None);
    assert_eq!(code, 0, "{addr}");
    let mut connection = expect(std::net::TcpStream::connect(&addr));
    let request = format!("GET /metrics HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    expect(connection.write_all(request.as_bytes()));
    let mut response = String::new();
    expect(connection.read_to_string(&mut response));
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
    response
}

fn series_value(text: &str, series: &str) -> Option<f64> {
    text.lines()
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' '))
        .map(|value| expect(value.parse()))
}

#[test]
fn metrics_need_a_server() {
    let (result, code) = extension().testing().call("metrics", None);
    assert_ne!(code, 0);
    assert!(result.contains("not started"), "{result}");
}

#[test]
fn metrics_name_the_adapter_and_count_calls() {
    let extension = extension().testing();
    // Before there is a server, and counted all the same.
    let (_, code) = extension.call("group:remove", Some(vec![quoted("g1")]));
    assert_ne!(code, 0);
    let (_, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);
    let args = group_upsert_args("g1", "WEST", "[]");
    let (_, code) = extension.call("group:upsert", Some(args));
    assert_eq!(code, 0);

    let text = scrape(&extension);
    assert!(
        text.contains(r#"minerva_build_info{adapter="arma3","#),
        "{text}"
    );
    let calls = |command: &str, result: &str| {
        let labels = format!(r#"{{command="{command}",result="{result}"}}"#);
        series_value(
            &text,
            &format!("minerva_arma_extension_calls_total{labels}"),
        )
    };
    assert_eq!(calls("group:remove", "error"), Some(1.0));
    assert_eq!(calls("start", "ok"), Some(1.0));
    assert_eq!(calls("group:upsert", "ok"), Some(1.0));
    assert_eq!(calls("group:upsert", "error"), Some(0.0));
    let timed = r#"minerva_arma_extension_call_duration_seconds_count{command="group:upsert"}"#;
    assert_eq!(series_value(&text, timed), Some(1.0));
    // What the shared server counts is there as well.
    let updates = r#"minerva_engine_updates_received_total{kind="group_upsert"}"#;
    assert_eq!(series_value(&text, updates), Some(1.0));

    // Counters go on after the server was restarted.
    assert_eq!(extension.call("stop", None).1, 0);
    let (_, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);
    let starts = r#"minerva_arma_extension_calls_total{command="start",result="ok"}"#;
    assert_eq!(series_value(&scrape(&extension), starts), Some(2.0));
}

#[test]
fn metrics_report_the_health_of_the_game_while_there_is_a_mission() {
    let extension = extension().testing();
    let (_, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);
    assert_eq!(series_value(&scrape(&extension), "minerva_arma_fps"), None);

    // As `fnc_reportHealth.sqf` sends it.
    for _ in 0..2 {
        let args = ["[47.5,31.25]", "1234.5", "[2,150,3]", "[40,60]"];
        let args = args.map(str::to_string).to_vec();
        let (result, code) = extension.call("sim:health", Some(args));
        assert_eq!(code, 0, "{result}");
    }
    let text = scrape(&extension);
    for (series, expected) in [
        ("minerva_arma_fps", 47.5),
        ("minerva_arma_fps_min", 31.25),
        ("minerva_arma_mission_time_seconds", 1234.5),
        ("minerva_arma_players", 2.0),
        ("minerva_arma_ai_units", 150.0),
        ("minerva_arma_watched_groups", 3.0),
        (r#"minerva_arma_push_turns_total{result="pushed"}"#, 80.0),
        (r#"minerva_arma_push_turns_total{result="skipped"}"#, 120.0),
    ] {
        assert_eq!(series_value(&text, series), Some(expected), "{series}");
    }

    assert_eq!(extension.call("reset", None).1, 0);
    let text = scrape(&extension);
    assert_eq!(series_value(&text, "minerva_arma_fps"), None);
    let pushed = r#"minerva_arma_push_turns_total{result="pushed"}"#;
    assert_eq!(series_value(&text, pushed), Some(80.0));
}

#[test]
fn metrics_count_what_was_decided_about_followers() {
    let extension = extension().testing();
    let (_, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);
    // All stand still far behind: one to be kicked for the first time, one to be
    // kicked again where the first kick was in vain, one to be handed back, one
    // to be given up, and one that is new.
    let followers = [
        r#"["watching",[0,0],44,[]]"#,
        r#"["watching",[0,0],44,[[0,0],90,1]]"#,
        r#"["kicked",[[0,0],19,1]]"#,
        r#"["watching",[0,0],44,[[0,0],90,5]]"#,
        "[]",
    ]
    .map(|memory| format!("[[0,0],{memory}]"));
    let args = [
        "5",
        "false",
        "[500,0]",
        &format!("[{}]", followers.join(",")),
    ];
    let args = args.map(str::to_string).to_vec();
    let (result, code) = extension.call("followers:step", Some(args));
    assert_eq!(code, 0, "{result}");

    let text = scrape(&extension);
    for (series, expected) in [
        (
            r#"minerva_arma_follower_kicks_total{direction="toward"}"#,
            1.0,
        ),
        (
            r#"minerva_arma_follower_kicks_total{direction="back"}"#,
            1.0,
        ),
        (
            r#"minerva_arma_follower_kicks_total{direction="left"}"#,
            0.0,
        ),
        ("minerva_arma_follower_hand_backs_total", 1.0),
        ("minerva_arma_follower_give_ups_total", 1.0),
    ] {
        assert_eq!(series_value(&text, series), Some(expected), "{series}");
    }
}

#[test]
fn a_taken_metrics_port_is_reported_and_costs_nothing_else() {
    let taken = expect(std::net::TcpListener::bind("127.0.0.1:0"));
    let addr = expect(taken.local_addr());
    let extension = minerva::extension(addr).testing();
    let (_, code) = extension.call("start", Some(vec![quoted("127.0.0.1:0")]));
    assert_eq!(code, 0);
    let (reason, code) = extension.call("metrics", None);
    assert_ne!(code, 0);
    assert!(reason.contains(&addr.to_string()), "{reason}");
    let (_, code) = extension.call("group:upsert", Some(group_upsert_args("g1", "WEST", "[]")));
    assert_eq!(code, 0);
}
