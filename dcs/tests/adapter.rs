//! The adapter as a client sees it: the shipped Lua files run against a mock of
//! DCS, and a real tonic client talks to the server they start.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use minerva_dcs_adapter::bridge::Adapter;
use minerva_server::proto::command_service_client::CommandServiceClient;
use minerva_server::proto::group_service_client::GroupServiceClient;
use minerva_server::proto::location_service_client::LocationServiceClient;
use minerva_server::proto::send_command_request::Command;
use minerva_server::proto::simulation_service_client::SimulationServiceClient;
use minerva_server::proto::subscribe_group_updates_response::Event;
use minerva_server::proto::*;
use tokio_stream::StreamExt;
use tonic::transport::Channel;

mod common;

use common::{EMPTY_MAP, Sim, adapter, any_port, expect, expect_some, hook_environment};

const AIRPLANE: i32 = 0;
const HELICOPTER: i32 = 1;
const GROUND: i32 = 2;
const SHIP: i32 = 3;
const TRAIN: i32 = 4;

struct Client {
    channel: Channel,
}

impl Client {
    async fn connect(sim: &Sim) -> Self {
        let endpoint = expect(Channel::from_shared(sim.url()));
        Self {
            channel: expect(endpoint.connect().await),
        }
    }

    async fn info(&self) -> Result<SimulationInfo, tonic::Status> {
        SimulationServiceClient::new(self.channel.clone())
            .get_simulation_info(GetSimulationInfoRequest {})
            .await
            .map(|response| expect_some(response.into_inner().info))
    }

    async fn groups(&self) -> Vec<Group> {
        let request = ListGroupsRequest { side: None };
        let mut client = GroupServiceClient::new(self.channel.clone());
        let mut groups = expect(client.list_groups(request).await)
            .into_inner()
            .groups;
        groups.sort_by(|a, b| a.id.cmp(&b.id));
        groups
    }

    async fn group(&self, id: &str) -> Group {
        expect_some(self.groups().await.into_iter().find(|g| g.id == id))
    }

    async fn locations(&self) -> Vec<Location> {
        let request = ListLocationsRequest { side: None };
        let mut client = LocationServiceClient::new(self.channel.clone());
        expect(client.list_locations(request).await)
            .into_inner()
            .locations
    }

    /// Sends a command without letting the simulation go on.
    fn start(&self, command: Command) -> tokio::task::JoinHandle<SendCommandResponse> {
        let mut client = CommandServiceClient::new(self.channel.clone());
        let request = SendCommandRequest {
            command: Some(command),
        };
        tokio::spawn(async move { expect(client.send_command(request).await).into_inner() })
    }

    /// Sends a command and runs the simulation until it is answered.
    async fn send(&self, sim: &Sim, command: Command) -> SendCommandResponse {
        let sent = self.start(command);
        while !sent.is_finished() {
            sim.run_unchecked(0.1);
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        expect(sent.await)
    }

    async fn succeed(&self, sim: &Sim, command: Command) {
        let response = self.send(sim, command).await;
        assert_eq!(response.result(), CommandResult::Success, "{response:?}");
    }

    async fn refused(&self, sim: &Sim, command: Command, reason: &str) {
        let response = self.send(sim, command).await;
        assert_eq!(response.result(), CommandResult::Failure);
        assert!(response.reason.contains(reason), "{response:?}");
    }
}

fn target(x: f64, y: f64, z: Option<f64>) -> CommandTarget {
    CommandTarget { x, y, z }
}

fn move_to(group: &str, position: CommandTarget) -> Command {
    Command::Move(MoveCommand {
        position: Some(position),
        group_id: group.to_string(),
    })
}

fn patrol(group: &str, waypoints: Vec<CommandTarget>, r#loop: bool) -> Command {
    Command::Patrol(PatrolCommand {
        group_id: group.to_string(),
        waypoints,
        r#loop,
    })
}

fn stop(group: &str) -> Command {
    Command::Stop(StopCommand {
        group_id: group.to_string(),
    })
}

fn scenario(groups: &str) -> String {
    format!("{EMPTY_MAP}\n{groups}")
}

async fn start(scenario: &str) -> (Sim, Client) {
    start_with(&adapter(), &any_port(), scenario).await
}

async fn start_with(adapter: &Arc<Adapter>, folder: &Path, scenario: &str) -> (Sim, Client) {
    let sim = Sim::new(adapter, folder, scenario);
    sim.settle();
    let client = Client::connect(&sim).await;
    (sim, client)
}

/// The controller calls since the last look, as "method id".
fn calls(sim: &Sim) -> Vec<String> {
    sim.eval(
        r#"
        local calls = {}
        for i, call in ipairs(mock.calls) do
            calls[i] = call.method .. " " .. tostring(call.argument.id)
        end
        mock.calls = {}
        return calls
        "#,
    )
}

/// A field of the last task given out.
fn last_task<T: mlua::FromLuaMulti>(sim: &Sim, path: &str) -> T {
    sim.eval(&format!("return mock.calls[#mock.calls].argument{path}"))
}

fn position(group: &Group) -> Position {
    expect_some(
        group.units[0]
            .state
            .as_ref()
            .and_then(|state| state.position),
    )
}

fn category(group: &Group) -> UnitCategory {
    group.units[0].category()
}

// --- state --------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_groups_of_every_category() {
    let (_sim, client) = start(&scenario(&format!(
        r#"
        mock.add_group{{ name = "Eagle", category = {AIRPLANE}, coalition = 2, count = 2,
            x = -1000.26, y = 5000, z = -2000, fuel = 0.5, heading = math.rad(270),
            velocity = {{ x = 1, y = 2, z = -200 }}, life = 5,
            units = {{ {{ player = "Maverick", life = 10 }}, {{ fuel = 1.5 }} }} }}
        mock.add_group{{ name = "Huey", category = {HELICOPTER}, coalition = 1 }}
        mock.add_group{{ name = "Squad", category = {GROUND}, coalition = 0,
            attributes = {{ Infantry = true }}, fuel = 0.1 }}
        mock.add_group{{ name = "Tanks", category = {GROUND}, coalition = 1 }}
        mock.add_group{{ name = "Fleet", category = {SHIP}, coalition = 2 }}
        mock.add_group{{ name = "Express", category = {TRAIN}, coalition = 2 }}
        "#
    )))
    .await;

    let groups = client.groups().await;
    let summary: Vec<_> = groups
        .iter()
        .map(|g| (g.id.as_str(), g.side(), category(g)))
        .collect();
    assert_eq!(
        summary,
        [
            ("Eagle", Side::Blufor, UnitCategory::Plane),
            ("Express", Side::Blufor, UnitCategory::Vehicle),
            ("Fleet", Side::Blufor, UnitCategory::Ship),
            ("Huey", Side::Opfor, UnitCategory::Helicopter),
            ("Squad", Side::Independent, UnitCategory::Infantry),
            ("Tanks", Side::Opfor, UnitCategory::Vehicle),
        ]
    );

    let eagle = &groups[0];
    assert_eq!(eagle.name, "Eagle");
    assert!(eagle.player_controlled);
    assert!(!eagle.has_task);
    assert_eq!(
        eagle.readiness,
        Some(GroupReadiness {
            fuel_state: 0.75,
            ammo_state: 1.0,
            health_state: 0.75
        })
    );
    assert_eq!(eagle.units.len(), 2);
    assert_eq!(eagle.units[0].id, "Eagle-1");
    assert_eq!(eagle.units[0].r#type, "F-15C");
    let state = expect_some(eagle.units[0].state.clone());
    assert_eq!(
        state.position,
        Some(Position {
            x: -2000.0,
            y: -1000.3,
            z: 5000.0
        })
    );
    assert_eq!(state.orientation.map(|o| o.direction), Some(270.0));
    assert_eq!(
        state.velocity,
        Some(Velocity {
            x: -200.0,
            y: 1.0,
            z: 2.0
        })
    );
    assert_eq!(
        expect_some(groups[4].readiness).fuel_state,
        1.0,
        "DCS has no fuel model for ground units"
    );
    assert!(groups[1..].iter().all(|group| !group.player_controlled));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_the_world_its_time_and_the_wind() {
    let (sim, client) = start(&scenario(&format!(
        r#"
        mock.add_airbase{{ name = "FARP Kiev", category = 1, coalition = 1, x = 0, y = 5, z = 0 }}
        mock.add_airbase{{ name = "Stennis", category = 2, coalition = 2, x = 0, y = 0, z = 0 }}
        mock.add_airbase{{ name = "Senaki", category = 0, coalition = 3, x = -281713, y = 13, z = 647369 }}
        mock.add_group{{ name = "Far", category = {GROUND}, x = 123456, z = -654321 }}
        "#
    )))
    .await;

    let info = expect(client.info().await);
    assert_eq!(info.engine, "dcs");
    assert_eq!(info.world_name, "Caucasus");
    assert_eq!(info.geo_reference, None);
    assert_eq!(
        info.world_bounds,
        Some(WorldBounds {
            min_x_meters: -760_000.0,
            min_y_meters: -460_000.0,
            max_x_meters: 750_000.0,
            max_y_meters: 230_000.0
        })
    );
    let supported: Vec<_> = info.supported_commands().collect();
    assert_eq!(
        supported,
        [CommandKind::Move, CommandKind::Patrol, CommandKind::Stop]
    );
    // 2026-01-01 08:00, and the second the adapter waits before it starts.
    assert_eq!(info.simulation_start_sim_time, 1_767_225_600 + 28_801);

    let locations = client.locations().await;
    let summary: Vec<_> = locations
        .iter()
        .map(|l| (l.id.as_str(), l.owner(), l.capabilities.len()))
        .collect();
    assert_eq!(
        summary,
        [
            ("Batumi", Side::Blufor, 1),
            ("FARP Kiev", Side::Opfor, 0),
            ("Senaki", Side::Unspecified, 1),
        ]
    );
    sim.exec("mock.airbase(1).coalition = 1");
    sim.run(12.0);
    assert_eq!(client.locations().await[0].owner(), Side::Opfor);

    let mut updates = expect(
        SimulationServiceClient::new(client.channel.clone())
            .subscribe_simulation_updates(SubscribeSimulationUpdatesRequest {})
            .await,
    )
    .into_inner();
    let state = expect_some(expect(expect_some(updates.next().await)).state);
    let weather = expect_some(state.weather);
    assert_eq!(weather.wind_speed, 5.0);
    assert_eq!(weather.wind_direction, 3_f32.atan2(4.0));
    let elapsed = state.simulation_time - info.simulation_start_sim_time;
    assert!((14..=17).contains(&elapsed), "{elapsed}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn follows_spawns_deaths_and_activation() {
    let (sim, client) = start(&scenario(&format!(
        r#"
        mock.add_group{{ name = "Alpha", category = {GROUND}, count = 3 }}
        mock.add_group{{ name = "Later", category = {GROUND}, active = false }}
        "#
    )))
    .await;
    assert_eq!(client.groups().await.len(), 1);

    sim.exec("mock.kill_unit('Alpha', 2)");
    sim.exec(&format!(
        "mock.add_group{{ name = 'Bravo', category = {GROUND} }} mock.add_static()"
    ));
    sim.exec("for _, unit in ipairs(mock.group('Later').units) do unit.active = true end");
    sim.run(3.0);
    let groups = client.groups().await;
    let summary: Vec<_> = groups
        .iter()
        .map(|g| (g.id.as_str(), g.units.len()))
        .collect();
    assert_eq!(summary, [("Alpha", 2), ("Bravo", 1), ("Later", 1)]);

    sim.exec("mock.kill('Alpha')");
    sim.run(3.0);
    assert_eq!(client.groups().await.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn names_in_other_encodings_work() {
    let (sim, client) = start(&scenario(&format!(
        r#"mock.add_group{{ name = "Gr\252n \"1\"", category = {GROUND} }}
        mock.add_group{{ name = "Танк", category = {GROUND} }}"#
    )))
    .await;
    let groups = client.groups().await;
    let ids: Vec<_> = groups.iter().map(|g| g.id.as_str()).collect();
    assert_eq!(ids, [r#"Gr\xFCn "1""#, "Танк"]);
    for id in ids {
        client.succeed(&sim, stop(id)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_that_cannot_be_read_does_not_disturb_the_others() {
    let (sim, client) = start(&scenario(&format!(
        r#"mock.add_group{{ name = "Alpha", category = {GROUND} }}
        mock.add_group{{ name = "Bravo", category = {GROUND} }}"#
    )))
    .await;
    sim.exec("mock.group('Alpha').unreadable = true mock.group('Bravo').units[1].position.x = 777");
    sim.run_unchecked(5.0);
    assert_eq!(position(&client.group("Bravo").await).y, 777.0);
    let errors = sim.errors();
    assert_eq!(errors.len(), 1, "reported once: {errors:?}");
    assert!(errors[0].contains("cannot read Alpha"));

    // Nothing was handed to the engine, so the failure is a definite one.
    let response = client.send(&sim, stop("Alpha")).await;
    assert!(response.reason.contains("cannot read Alpha"));
    assert!(!response.reason.contains("outcome unknown"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_value_that_makes_no_sense_only_affects_its_group() {
    let (sim, client) = start(&scenario(&format!(
        r#"for i = 1, 30 do mock.add_group{{ name = "Group " .. i, category = {GROUND} }} end"#
    )))
    .await;
    sim.exec(
        "mock.group('Group 1').units[1].fuel = 'plenty'
        for i = 1, 30 do mock.group('Group ' .. i).units[1].position.x = 777 end",
    );
    sim.run_unchecked(5.0);
    for group in client.groups().await {
        let expected = if group.id == "Group 1" { 0.0 } else { 777.0 };
        assert_eq!(position(&group).y, expected, "{}", group.id);
    }
    let errors = sim.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("Group 1"), "{errors:?}");
    assert!(errors[0].contains("fuel"), "{errors:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_airbase_that_cannot_be_read_does_not_keep_the_server_down() {
    let sim = Sim::new(
        &adapter(),
        &any_port(),
        &scenario(
            r#"
            mock.add_airbase{ name = "Broken", category = 0, coalition = 1, x = 0, y = 0, z = 0,
                unreadable = true }
            mock.add_airbase{ name = "Odd", category = "large", coalition = 1, x = 0, y = 0, z = 0 }
            mock.add_airbase{ name = "Kobuleti", category = 0, coalition = 1, x = 0, y = 0, z = 0 }
            "#,
        ),
    );
    // Past the first refresh, which must not stumble over them either.
    sim.run_unchecked(15.0);
    let client = Client::connect(&sim).await;
    let names: Vec<_> = client.locations().await.into_iter().map(|l| l.id).collect();
    assert_eq!(names, ["Batumi", "Kobuleti"]);
    let errors = sim.errors();
    assert_eq!(errors.len(), 2, "{errors:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reading_slows_down_when_it_is_expensive() {
    let groups = scenario(&format!(
        r#"for i = 1, 300 do mock.add_group{{ name = "Group " .. i, category = {GROUND} }} end"#
    ));
    let (sim, client) = start(&groups).await;
    // How long it takes until a change to every group is visible.
    let mut round = 0.0;
    let mut sweep = async |read_cost: f64| {
        round += 1.0;
        sim.exec(&format!(
            "mock.read_cost = {read_cost}
            for i = 1, 300 do mock.group('Group ' .. i).units[1].position.x = {round} end"
        ));
        let mut ticks = 0;
        while client.groups().await.iter().any(|g| position(g).y != round) {
            sim.run(0.1);
            ticks += 1;
        }
        ticks
    };
    let cheap = sweep(0.0).await;
    assert!(cheap <= 35, "{cheap} ticks");
    // At 1 ms per group, two of them use up a tick's 2 ms.
    sweep(0.001).await;
    let expensive = sweep(0.001).await;
    assert!(expensive >= 100, "{expensive} ticks");
}

/// A stall, after which mission time has moved on without any ticks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_jump_in_time_does_not_cause_a_burst_of_ticks() {
    let (sim, client) = start(&scenario(&format!(
        r#"mock.add_group{{ name = "Tanks", category = {GROUND} }}"#
    )))
    .await;
    let before: usize = sim.eval("return mock.timer_runs");
    sim.jump(60.0);
    assert_eq!(sim.eval::<usize>("return mock.timer_runs"), before + 1);
    sim.run(3.0);
    client.succeed(&sim, stop("Tanks")).await;
}

/// With the simulation running much faster than real time, a limit per tick
/// would not protect subscribers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_burst_limit_holds_however_fast_the_simulation_runs() {
    let sim = Sim::new(
        &adapter(),
        &any_port(),
        &scenario(&format!(
            r#"mock.speed = 0
            for i = 1, 700 do mock.add_group{{ name = "Group " .. i, category = {GROUND} }} end"#
        )),
    );
    sim.run(20.0);
    let client = Client::connect(&sim).await;
    assert_eq!(client.groups().await.len(), 64);
    sim.exec("mock.speed = 1");
    sim.run(5.0);
    assert_eq!(client.groups().await.len(), 700);
}

/// Lets a subscriber keep up while many groups appear and vanish at once, and
/// checks that no tick sends more than it may.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn never_publishes_more_than_64_groups_per_tick() {
    const GROUPS: usize = 700;
    let scenario = scenario(&format!(
        r#"for i = 1, {GROUPS} do
            mock.add_group{{ name = "Group " .. i, category = {GROUND} }}
        end"#
    ));
    let sim = Sim::new(&adapter(), &any_port(), &scenario);
    // The first tick starts the server.
    sim.run(1.1);
    let client = Client::connect(&sim).await;
    let mut updates = expect(
        GroupServiceClient::new(client.channel.clone())
            .subscribe_group_updates(SubscribeGroupUpdatesRequest { side: None })
            .await,
    )
    .into_inner();

    let mut count = client.groups().await.len();
    while count < GROUPS {
        sim.run(0.1);
        let now = client.groups().await.len();
        assert!(now - count <= 64, "{count} -> {now}");
        count = now;
    }

    sim.exec(&format!(
        "for i = 1, {GROUPS} do mock.kill('Group ' .. i) end"
    ));
    while count > 0 {
        sim.run(0.1);
        let now = client.groups().await.len();
        assert!(count - now <= 64, "{count} -> {now}");
        count = now;
    }

    let mut removed = 0;
    while removed < GROUPS {
        let update = expect(expect_some(updates.next().await));
        if let Some(Event::RemovedId(_)) = update.event {
            removed += 1;
        }
    }
}

// --- commands -----------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ground_groups_move_and_stop() {
    let (sim, client) = start(&scenario(&format!(
        r#"mock.add_group{{ name = "Tanks", category = {GROUND}, x = 1000, z = -1000 }}"#
    )))
    .await;
    client
        .succeed(&sim, move_to("Tanks", target(-1000.0, 1400.0, None)))
        .await;
    assert_eq!(calls(&sim), ["setCommand StopRoute", "setTask Mission"]);
    sim.run(3.0);
    let moving = client.group("Tanks").await;
    assert!(moving.has_task);
    assert_eq!(
        moving.waypoints,
        [Waypoint {
            r#type: WaypointType::Move as i32,
            position: Some(Position {
                x: -1000.0,
                y: 1400.0,
                z: 50.0
            }),
        }]
    );
    let at = position(&moving);
    assert!(at.x == -1000.0 && at.y > 1000.0, "{at:?}");

    client.succeed(&sim, stop("Tanks")).await;
    assert_eq!(calls(&sim), ["setTask Hold", "setCommand StopRoute"]);
    sim.run(2.0);
    let stopped = client.group("Tanks").await;
    assert!(!stopped.has_task && stopped.waypoints.is_empty());
    sim.run(5.0);
    assert_eq!(position(&client.group("Tanks").await), position(&stopped));

    // A stopped group moves again, and is done once it gets there.
    client
        .succeed(&sim, move_to("Tanks", target(-1000.0, 1400.0, None)))
        .await;
    sim.run(60.0);
    let arrived = client.group("Tanks").await;
    assert_eq!(position(&arrived).y, 1400.0);
    assert!(!arrived.has_task);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aircraft_get_altitudes_and_orbit_at_the_end() {
    let (sim, client) = start(&scenario(&format!(
        r#"
        mock.ground = 1000
        mock.add_group{{ name = "Eagle", category = {AIRPLANE}, y = 5000 }}
        mock.add_group{{ name = "Huey", category = {HELICOPTER}, y = 1100 }}
        "#
    )))
    .await;
    let last = ".params.route.points[2]";
    let orbit = format!("{last}.task.params.tasks[1]");
    for (group, z, altitude) in [
        ("Eagle", None, 5000.0),
        ("Eagle", Some(2500.0), 2500.0),
        ("Huey", None, 1300.0),
    ] {
        client
            .succeed(&sim, move_to(group, target(20_000.0, 30_000.0, z)))
            .await;
        assert!(last_task::<bool>(&sim, ".params.airborne"));
        assert_eq!(last_task::<f64>(&sim, &format!("{last}.alt")), altitude);
        assert_eq!(last_task::<String>(&sim, &format!("{orbit}.id")), "Orbit");
        assert_eq!(
            last_task::<f64>(&sim, &format!("{orbit}.params.altitude")),
            altitude
        );
        assert_eq!(
            last_task::<f64>(&sim, &format!("{orbit}.params.point.x")),
            30_000.0
        );
        sim.run(1.5);
        let waypoint = expect_some(client.group(group).await.waypoints[0].position);
        assert_eq!(waypoint.z, altitude);
        calls(&sim);
    }

    for group in ["Eagle", "Huey"] {
        client.succeed(&sim, stop(group)).await;
        assert_eq!(calls(&sim), ["setTask Orbit"]);
    }
    sim.run(2.0);
    assert!(!client.group("Eagle").await.has_task);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aircraft_on_the_ground_can_only_be_stopped() {
    let (sim, client) = start(&scenario(&format!(
        r#"mock.add_group{{ name = "Huey", category = {HELICOPTER} }}"#
    )))
    .await;
    let there = vec![target(5_000.0, 0.0, None), target(0.0, 0.0, None)];
    let patrol = patrol("Huey", there, true);
    client.succeed(&sim, patrol.clone()).await;
    calls(&sim);

    // It lands on the way, which does not end its patrol...
    sim.exec("mock.group('Huey').units[1].in_air = false");
    sim.run(2.0);
    assert!(client.group("Huey").await.has_task);
    client.refused(&sim, patrol, "on the ground").await;
    assert!(calls(&sim).is_empty());

    // ...but a Stop does, for good.
    client.succeed(&sim, stop("Huey")).await;
    assert_eq!(calls(&sim), ["resetTask nil"]);
    sim.run(300.0);
    assert!(!client.group("Huey").await.has_task);
    assert!(calls(&sim).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_patrol_that_is_too_long_harms_nobody_else() {
    let (sim, client) = start(&scenario(&format!(
        r#"mock.add_group{{ name = "Alpha", category = {GROUND} }}
        mock.add_group{{ name = "Bravo", category = {GROUND} }}"#
    )))
    .await;
    let waypoints = |count: u32| -> Vec<_> {
        (1..=count)
            .map(|i| target(f64::from(i) * 200.0, 0.0, None))
            .collect()
    };
    // Both are waiting when the next tick comes.
    let long = client.start(patrol("Alpha", waypoints(20_000), false));
    let other = client.start(stop("Bravo"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    sim.run(0.1);
    let long = expect(long.await);
    assert_eq!(long.result(), CommandResult::Failure);
    assert_eq!(
        long.reason,
        "20000 waypoints are too many, at most 100 are possible"
    );
    assert_eq!(expect(other.await).result(), CommandResult::Success);

    client
        .succeed(&sim, patrol("Alpha", waypoints(100), false))
        .await;
    sim.run(3.0);
    assert_eq!(client.group("Alpha").await.waypoints.len(), 100);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_loop_too_small_for_the_group_is_refused() {
    let (sim, client) = start(&scenario(&format!(
        r#"mock.add_group{{ name = "Eagle", category = {AIRPLANE} }}"#
    )))
    .await;
    let points = vec![target(0.0, 0.0, None), target(1_400.0, 0.0, None)];
    client
        .refused(&sim, patrol("Eagle", points, true), "3000 m apart")
        .await;
    assert!(calls(&sim).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ships_move_and_stop() {
    let (sim, client) = start(&scenario(&format!(
        r#"mock.add_group{{ name = "Fleet", category = {SHIP} }}"#
    )))
    .await;
    client
        .succeed(&sim, move_to("Fleet", target(5_000.0, 0.0, None)))
        .await;
    sim.run(3.0);
    assert!(client.group("Fleet").await.has_task);
    client.succeed(&sim, stop("Fleet")).await;
    assert_eq!(calls(&sim), ["setTask Mission", "setTask Mission"]);
    sim.run(2.0);
    let stopped = position(&client.group("Fleet").await);
    sim.run(5.0);
    assert_eq!(position(&client.group("Fleet").await), stopped);
    assert!(stopped.x > 0.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_looped_patrol_goes_round_until_stopped() {
    // Within reach of the mock's speeds, and further apart than a plane or ship
    // needs to be from a waypoint to count as there.
    for (category, leg) in [
        (GROUND, 300.0),
        (SHIP, 1_100.0),
        (HELICOPTER, 2_000.0),
        (AIRPLANE, 8_000.0),
    ] {
        let (sim, client) = start(&scenario(&format!(
            r#"mock.add_group{{ name = "Patrol", category = {category} }}"#
        )))
        .await;
        let square = vec![
            target(leg, 0.0, None),
            target(leg, leg, None),
            target(0.0, 0.0, None),
        ];
        client
            .succeed(&sim, patrol("Patrol", square.clone(), true))
            .await;
        calls(&sim);
        sim.run(leg / 10.0 * 8.0);
        let laps = calls(&sim)
            .iter()
            .filter(|call| *call == "setTask Mission")
            .count();
        assert!(laps >= 2, "category {category}: {laps} laps");
        let group = client.group("Patrol").await;
        assert!(group.has_task && !group.waypoints.is_empty());

        client.succeed(&sim, stop("Patrol")).await;
        calls(&sim);
        sim.run(leg / 10.0 * 4.0);
        assert!(calls(&sim).is_empty(), "category {category} was sent again");

        // Without `loop` it ends at the last waypoint.
        client.succeed(&sim, patrol("Patrol", square, false)).await;
        calls(&sim);
        sim.run(leg / 10.0 * 6.0);
        assert!(calls(&sim).is_empty(), "category {category} was sent again");
        assert!(!client.group("Patrol").await.has_task);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_what_cannot_be_carried_out() {
    let (sim, client) = start(&scenario(&format!(
        r#"
        mock.add_group{{ name = "Player", category = {GROUND}, count = 2, units = {{ {{}}, {{ player = "Bob" }} }} }}
        mock.add_group{{ name = "Express", category = {TRAIN} }}
        mock.add_group{{ name = "Doomed", category = {GROUND} }}
        mock.add_group{{ name = "Broken", category = {GROUND}, }}
        mock.group("Broken").broken = true
        "#
    )))
    .await;
    let there = target(1.0, 2.0, None);
    client
        .refused(&sim, move_to("Nobody", there), "unknown group")
        .await;
    client
        .refused(&sim, move_to("Player", there), "a player is in the group")
        .await;
    client.refused(&sim, stop("Express"), "trains").await;
    let attack = Command::SearchAndDestroy(SearchAndDestroyCommand {
        position: Some(there),
        group_id: "Doomed".to_string(),
    });
    client.refused(&sim, attack, "not supported").await;

    // Dead, but the server has not heard of it yet.
    sim.exec("mock.kill('Doomed')");
    client.refused(&sim, stop("Doomed"), "gone").await;
    assert!(calls(&sim).is_empty());

    // Spawned a moment ago; the mock fails the test if it gets a task.
    sim.exec(&format!(
        "mock.add_group{{ name = 'Fresh', category = {GROUND} }}"
    ));
    while client.groups().await.iter().all(|g| g.id != "Fresh") {
        sim.run(0.1);
    }
    client.refused(&sim, stop("Fresh"), "try again").await;
    sim.run(2.0);
    client.succeed(&sim, stop("Fresh")).await;

    // The same for a name that is used again.
    sim.exec(&format!(
        "mock.kill('Fresh') mock.add_group{{ name = 'Fresh', category = {GROUND} }}"
    ));
    client.refused(&sim, stop("Fresh"), "try again").await;
    sim.run(2.0);

    // Raised by the engine while it was given the order.
    let response = client.send(&sim, stop("Broken")).await;
    assert_eq!(response.result(), CommandResult::Failure);
    assert!(response.reason.contains("controller of Broken is broken"));
    assert!(response.reason.ends_with("outcome unknown"));
    assert!(sim.errors()[0].contains("controller of Broken is broken"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_order_reported_as_timed_out_is_never_carried_out() {
    // Orders are good for half a second, and time out after one and a half.
    let adapter = Arc::new(Adapter::new(Duration::from_millis(1_500), common::ANY_PORT));
    let groups = scenario(&format!(
        r#"mock.add_group{{ name = "Tanks", category = {GROUND} }}"#
    ));
    let (sim, client) = start_with(&adapter, &any_port(), &groups).await;

    // The simulation is paused for longer than the timeout.
    sim.exec("mock.paused = true");
    let response = client.send(&sim, stop("Tanks")).await;
    assert_eq!(response.reason, "timeout: outcome unknown");
    sim.exec("mock.paused = false");
    sim.run(3.0);
    assert!(calls(&sim).is_empty());

    // It resumes when the order is stale but not yet reported as such.
    let sent = client.start(stop("Tanks"));
    let resume = Instant::now() + Duration::from_millis(800);
    while Instant::now() < resume {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    sim.run(3.0);
    assert!(calls(&sim).is_empty());
    assert_eq!(expect(sent.await).reason, "timeout: outcome unknown");

    client.succeed(&sim, stop("Tanks")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_order_that_expires_behind_another_is_not_carried_out() {
    let adapter = Arc::new(Adapter::new(Duration::from_millis(1_500), common::ANY_PORT));
    let groups = scenario(&format!(
        r#"mock.add_group{{ name = "Slow", category = {GROUND} }}
        mock.add_group{{ name = "Tanks", category = {GROUND} }}"#
    ));
    let (sim, client) = start_with(&adapter, &any_port(), &groups).await;
    // Both are picked up in time, but the first takes until the second is stale,
    // and is itself no longer in time once it is planned.
    sim.exec("mock.height_cost = 0.7");
    let slow = client.start(move_to("Slow", target(1_000.0, 0.0, None)));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let behind = client.start(stop("Tanks"));
    tokio::time::sleep(Duration::from_millis(50)).await;
    sim.run(0.1);
    for sent in [slow, behind] {
        let response = expect(sent.await);
        assert_eq!(response.reason, "the order expired before its turn came");
    }
    assert!(calls(&sim).is_empty());
}

// --- lifecycle ----------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_outlives_missions_but_their_state_does_not() {
    let adapter = adapter();
    let hook = hook_environment(&adapter);
    let folder = any_port();
    let mission = |name: &str| {
        scenario(&format!(
            r#"mock.add_group{{ name = "{name}", category = {GROUND} }}
            mock.add_group{{ name = "Common", category = {GROUND} }}"#
        ))
    };
    let (sim, client) = start_with(&adapter, &folder, &mission("First")).await;
    let url = sim.url();

    // An order the first mission does not get to carry out...
    let sent = client.start(stop("Common"));
    tokio::time::sleep(Duration::from_millis(100)).await;
    common::simulation_stop(&hook);
    drop(sim);
    assert_eq!(expect(sent.await).reason, "cancelled: outcome unknown");
    assert!(client.groups().await.is_empty());
    let info = client.info().await;
    assert_eq!(
        info.err().map(|status| status.code()),
        Some(tonic::Code::Unavailable)
    );

    // ...is not carried out by the next one, although it has such a group.
    let (sim, client) = start_with(&adapter, &folder, &mission("Second")).await;
    assert_eq!(sim.url(), url);
    let ids = |groups: Vec<Group>| groups.into_iter().map(|g| g.id).collect::<Vec<_>>();
    assert_eq!(ids(client.groups().await), ["Common", "Second"]);
    assert!(calls(&sim).is_empty());
    client.succeed(&sim, stop("Common")).await;
    drop(sim);

    // Without the hook, the next mission clears up after the last.
    let (_sim, client) = start_with(&adapter, &folder, &mission("Third")).await;
    assert_eq!(ids(client.groups().await), ["Common", "Third"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starts_as_soon_as_the_port_is_free() {
    let taken = expect(std::net::TcpListener::bind("127.0.0.1:0"));
    let address = expect(taken.local_addr());
    let folder = common::saved_games(Some(&format!("listen_address = '{address}'")));
    let sim = Sim::new(&adapter(), &folder, EMPTY_MAP);
    sim.run_unchecked(5.0);
    let errors = sim.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("cannot listen on"), "{errors:?}");
    drop(taken);
    sim.run_unchecked(10.0);
    let client = Client::connect(&sim).await;
    assert!(client.info().await.is_ok());
}
