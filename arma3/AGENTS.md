# AGENTS.md

Thin arma-rs + SQF wrapper around [`minerva-server`](../server): pushes Arma state into its
`StateCache` and executes commands it dispatches back. File paths are relative to this
directory; `cargo` commands run from the repo root, `hemtt` from here.

## Layout

- `src/lib.rs` — the `#[arma] fn init()` entry point and the command handlers arma-rs
  routes SQF `callExtension` calls to (`start`, `stop`, `reset`, `metrics`, `sim:info`, `sim:state`, `sim:locations`, `sim:health`,
  `followers:step`, `group:upsert`/`remove`, `unit:remove`, `command:ack`, `diagnostics`). Global state is a
  `Mutex<Option<Running>>` — commands other than `start`, `stop`, `reset`, `diagnostics`, `sim:health` and `followers:step` fail with
  "not started" until it's set. There is no `unit:upsert`: a unit's state only ever arrives embedded in
  its group's `group:upsert` (see below) -- `unit:remove` stays standalone, for the
  immediate removal `XEH_postInit.sqf`'s `EntityKilled`/`EntityDeleted` handlers send.
- `src/convert.rs` — Arma value <-> protocol/domain type conversions (side strings, unit
  category, waypoints, map locations, damage->health, wind vector -> speed/direction, Arma `date` -> unix time,
  `unit_from_parts` building the `Unit` embedded in a `group:upsert`).
- `src/followers.rs` — decides when a vehicle that stalled behind its leader is kicked and which way, handed back to
  the formation or given up, as a state machine per vehicle. It keeps no state: SQF holds each
  vehicle's between `followers:step` calls, without looking inside.
- `src/metrics.rs` — the metrics that only this adapter has (`../docs/metrics.md`). Every command is
  registered through the `observed!` macro in `src/lib.rs`, which counts and times it: a new one needs an
  entry in `Call`.
- `src/sink.rs` — `ArmaCommandSink`: turns a dispatched `minerva_server::Command` into an
  `ExtensionCallback` (`context.callback_data("minerva", "command", [id, type, groupId, ...])`),
  picked up by `fnc_onCallback`/`fnc_executeCommand` on the SQF side. Its `SUPPORTED` list
  is what `GetSimulationInfo` advertises and all the server will dispatch to it: a new command
  type needs a `case` in `fnc_executeCommand.sqf` and an entry there.
- `addons/main/` — the SQF side (CBA-macro layout, mirrors `arma3-dynops`'s `addons/main`).
  `fnc_pushGroup.sqf` builds one `group:upsert` payload per group (readiness,
  waypoints, and its full tracked-unit list together) and sends it unless it is unchanged
  since the last send (dirty-only pushes: `../docs/adapter.md`'s Push model).
  `fnc_schedulePush.sqf` is the per-frame handler that calls it: rather than pushing every
  group in the same frame, it spreads one push cycle (every eligible group, once) evenly
  across `TICK` seconds, and drains `fnc_requestGroupPush.sqf`'s dirty-group queue first
  each frame, for an event-driven push that can't wait for its regular turn (currently: a
  kill, so readiness and membership reflect it within a frame instead of up to `TICK`
  seconds later); those pushes pass `_force` so the unchanged check can't skip them.
  `fnc_reportHealth.sqf` sends the game's frame rate and other numbers for the metrics, in one call.
  `fnc_pushLocations.sqf` sends the map's named places once at init.
  `fnc_hasLivingMember.sqf` is the test for a group that can still take orders.
  `fnc_targetPosition.sqf` picks the height for a target that came without one.
  `fnc_executeCommand.sqf` carries out commands; each case starts from `fnc_clearOrders.sqf`,
  which also ends a running Support, so orders cannot pile up. A Support is a series of MOVE
  legs that `fnc_updateSupports.sqf` renews through `fnc_followGroup.sqf`. The other commands but
  Stop end in `fnc_beginRoute.sqf`, which starts the route and a watch over the group's followers.
  `fnc_updateRouteWatches.sqf` goes through the watches, `fnc_stepRouteWatch.sqf` collects one
  group's vehicles and carries out what `followers:step` answers, and `fnc_kickFollower.sqf` gives the
  order. All about a watch is in its `GVAR(routeWatches)` entry, so `fnc_clearOrders.sqf` ends it by
  deleting that. Supports, watches and the health report share one CBA handler that runs every `ORDERS_INTERVAL`.
  The `fnc_diag*.sqf` files are the opt-in AI diagnostics log. `fnc_diagStart.sqf` registers all
  of it, and only when the mode is on; the one other hook is in `fnc_executeCommand.sqf`.

## `group:upsert`'s shape

```
["group:upsert", [id, side, name, playerControlled, [fuel, ammo, health], supporting, currentWaypoint, waypoints, units]] call FUNC(call);
```

`waypoints` is `[[type, posASL], ...]`: every waypoint but the implicit index 0, completed ones
included, with `currentWaypoint` as the engine counts it (from index 0). `orders_from_route` in
`src/convert.rs` derives `has_task` and the waypoints to report from these, because Rust can be
tested and SQF cannot. The type is `waypointType`, except `STOP` for the `HOLD` that a Stop leaves
(recognized by its waypoint name), which is not reported.


`units` is `[[id, kind, type, posASL, dir, velocity, damage], ...]` -- no `group_id` per
unit: the server fills it in from the containing group
(`StateCache::upsert_group_with_units`), so an embedded unit can't disagree with which
group it's actually in. It's the group's *complete* current membership: any unit
previously reported under this group but missing from this call's list is dropped, and
`fnc_pushGroup.sqf` builds it from `units _group` filtered to `alive` (a unit that died
this tick is dropped here too, not upserted one last time -- `unit:remove` already
reported it immediately). A group left with no living member is not upserted at all: the addon
calls `group:remove` once, and upserts it again if it regains one. A crewed vehicle's whole crew maps to one `VEHICLE`/`HELICOPTER`/
`PLANE`/`SHIP` entry (see `fnc_vehicleOwner.sqf`), not one entry per crewman. `XEH_postInit.sqf`'s
`EntityKilled` handler re-derives a killed crew member's vehicle's owner and dirties that
group too, since a kill can hand the vehicle to another group's surviving crew.

## Configuration

`start`'s address comes from SQF (`GVAR(listenAddress)`, default `127.0.0.1:50051`) unless
the `MINERVA_LISTEN_ADDR` environment variable is set and non-empty, which overrides it. A
dedicated server has no mission hook to set the SQF variable, so its systemd unit sets the
env var instead. `resolve_listen_addr` in `src/lib.rs` holds the rule; see
`../docs/adapter.md` for the user-facing description. `MINERVA_DIAGNOSTICS` works the same way:
SQF cannot read the environment, so it asks through the `diagnostics` command.
`MINERVA_METRICS_ADDR` is read by `start`; the addon asks through `metrics` what came of it, to log it.

## The `minerva-server` dependency

A path dependency on `../server` through the root `[workspace.dependencies]`, so server
changes are picked up with no version bump.

## Testing

- `cargo test -p minerva-arma3` — unit tests (`src/lib.rs`, `src/convert.rs`, `src/followers.rs`) plus
  `tests/extension.rs`, which drives the extension through `arma_rs`'s `testing::Extension`
  (i.e. exactly the string-marshalled calls SQF would make) and, for the gRPC-facing tests,
  a real tonic client against the server `start` actually binds. `tests/listen_addr_env.rs`,
  `tests/metrics_addr_env.rs` and `tests/diagnostics_env.rs` are separate binaries with a single test each because they set
  environment variables process-wide.
- `cargo test -p minerva-arma3 --release` — the same tests against `arma-rs`'s strict string
  parsing, plus one that only exists in release (see Gotchas). CI runs debug only, so run this
  after changing a call's arguments.
- `cargo bench -p minerva-arma3` — `benches/extension.rs`, the full `group:upsert` call path
  (marshalling + `StateCache` write) for a 12-man-squad-plus-vehicle group, since that's the largest
  single call `fnc_pushGroup.sqf` makes, at most once per group per its turn in the push cycle, and
  `followers:step` for 3 and for 20 vehicles.
- `cargo llvm-cov --workspace --exclude minerva-dcs-module --all-features --ignore-filename-regex 'server/src/gen/'` —
  coverage with the same flags as CI, which posts a summary to the job summary.
- `hemtt check` (from this directory) — lints the SQF (`.hemtt/lints.toml`) and rapifies the
  addon config; run before opening a PR.
- `hemtt release` (from this directory) — builds `releases/minerva-latest.zip` with an
  `@minerva` top-level folder. It bundles `minerva_x64.dll`/`.so` if they sit in this
  directory (CI copies the release builds there; locally `cp ../target/release/libminerva.so
  minerva_x64.so`) and silently skips a missing one. Both files are gitignored.

## Gotchas

- `unwrap`/`expect` are denied by clippy lints in `Cargo.toml`: a panic in the extension kills the
  Arma process, so return an `Err` to SQF instead. Tests use small `expect` helper functions.
- Tests create the extension with `minerva::extension` and port 0 for metrics, not with `init`, whose
  default port only one of them could have.
- Tests that call `start` read `MINERVA_LISTEN_ADDR` and `MINERVA_METRICS_ADDR` from the environment; unset them in your
  shell if you export them for a local dedicated server, or those tests will bind them.
- `arma_rs::testing::Extension::call` args are the same strings a real `callExtension`
  call would send: string arguments must be quoted (`"\"g1\""`, not `"g1"`), everything
  else (numbers, arrays, bools) doesn't need to be.
- `arma_rs::Value` doesn't implement `IntoArma` directly — wrap it with
  `Value::direct(value)` when passing a pre-built `Value` to `callback_data`/as a command
  return value.
- `arma_rs::Extension`/`Context` hold an `Rc` internally, so they're `!Send`. Don't
  `tokio::spawn`/`spawn_blocking` anything that captures them — call their (sync, and in
  `callback_handler`'s case, blocking) methods directly in the current task instead; see
  `tests/extension.rs`'s `send_command_acked_via_callback_and_ack` for the pattern (spawn
  only the tonic client call, block the current task on `callback_handler`).
- `arma-rs` parses a `String` argument leniently in debug builds (which `cargo test` is) and
  strictly in release builds: an unquoted value such as the `any` SQF makes of a nil is
  accepted by the former and fails with retcode 30 (first argument) in the latter. Never
  trust a debug `cargo test` alone for marshalling; `validate_id` in `src/lib.rs` rejects an empty or
  `any` id in both. `BIS_fnc_netId` takes the object or group itself (`_unit call
  BIS_fnc_netId`); `[_unit] call BIS_fnc_netId` returns nil, which is what that failure was.
- `setCurrentWaypoint` only works where the group is local, unlike `addWaypoint` and
  `deleteWaypoint`. `fnc_startRoute.sqf` sends it to the group's owner; use that, not the
  command itself.
- SQF-side diagnostics use `diag_log` with a `[minerva]` prefix, not `BIS_fnc_error`: a Linux
  dedicated server has no `.rpt`, and `BIS_fnc_error`'s output isn't reliably in its console,
  which once left a failing push entirely silent. `fnc_call.sqf` logs every failed call and
  returns `nil`, so a caller that needs to know checks `isNil` on the result
  (`fnc_pushGroup.sqf` returns it as is, or `true` when it had no call to make;
  `fnc_schedulePush.sqf` counts the nils per cycle and logs the `true`s as skipped).
  Never log a group's or unit's name, nor the group or object itself, which prints it: log the
  netId. A player can name a group after themselves.
  Keep new log lines quiet in the steady state (log changes, not every frame) and list them
  in `../docs/adapter.md`'s Logging section.

## Docs

- `../docs/adapter.md` — this adapter's specific behavior within the protocol contract
  (`../docs/contract.md`): configuration, what it reports for fields the contract leaves up
  to the server, and which commands it supports.
- `../docs/in-game-testing.md` — runbook for an actual in-game smoke test against a real
  Arma 3 client.
