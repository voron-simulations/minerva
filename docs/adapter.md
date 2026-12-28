# minerva-arma3 adapter behavior

[`contract.md`](contract.md) defines what any client may rely on. This document covers only
what's specific to the Arma 3 adapter (`arma3/`) -- a client should not assume another
`minerva-server` engine plugin behaves the same way on any of these points.

## Configuration

- The gRPC listen address defaults to `127.0.0.1:50051`. SQF can change it by setting
  `GVAR(listenAddress)` before `postInit` runs (`arma3/addons/main/XEH_postInit.sqf`).
- The `MINERVA_LISTEN_ADDR` environment variable of the Arma process overrides whatever SQF
  passes to `start`. A dedicated server has no mission hook to set `GVAR(listenAddress)`, so
  this is how a service manager (e.g. a systemd unit) configures it. An empty value counts as
  unset; a non-empty but unparsable value makes `start` fail rather than fall back to SQF's
  address. `start` returns the address actually bound, so `:0` reports the real port, and the
  addon logs `[minerva] gRPC listening on <addr>` once it has started (see Logging).

## Push model

State reaches the server as one `group:upsert` call per sided group (west, east,
independent, civilian), carrying the group's name, readiness, waypoints and complete unit list.
Each group gets a turn every second (`TICK`), spread across that second instead of landing
in one frame. A turn only calls the extension if something changed:

- **Dirty-only.** The payload built for a turn is compared with the one last sent for that
  group. If they are equal and that push was less than `FULL_REFRESH` (10 s) ago, no call is
  made. An idle group therefore costs one call per 10 s instead of one per second. The
  periodic push is a safety net, not a heartbeat for clients (see
  [`contract.md`](contract.md)): it heals any gap between what the addon remembers sending
  and what the server holds, so no path that touches the server's cache has to invalidate
  that memory.
- **Quantized.** Values are rounded before both the comparison and the send: positions
  (units and waypoints) to 0.1 m, heading to 0.1 degrees, velocity to 0.01 m/s, and fuel and
  group health to 0.001. A unit's damage is truncated to 0.001 instead of rounded, so a
  living unit never rounds up to 1 and reports as destroyed. Engine floats jitter below
  these steps (an idle unit shows a velocity z of about 2e-6 and sub-millimetre position
  drift), which would make every payload differ. Positions are no finer than 0.1 m because
  SQF's 32-bit floats and the text `callExtension` passes keep no more at map coordinates
  of 10 km or more. The server never sees finer precision than this.
- **Forced after a kill.** The groups a kill affects are pushed on the next frame regardless
  of the comparison.
- **Retried on failure.** A failed call is not remembered, so the group's next turn sends it
  again.
- **Wiped-out groups are removed.** Arma can keep a group whose members are all dead or
  deleted. The addon removes it from the server at the next push (the next frame after a kill),
  so clients get a `removed_id`. A group that has no member yet is not published either. If the
  group gets a living member, for example because its player respawns, it is published again
  under the same id.
- A removed group's remembered payload is dropped with it, so the memory does not grow
  with every group ever created and a reused group ID is not compared against a dead group's
  payload.
- `Group.waypoints` omits the implicit index-0 start waypoint every Arma group has (a MOVE
  to its spawn position). It also omits `CYCLE` waypoints, which looped patrols end with: a
  `CYCLE` is the instruction to start over, placed on the route's first point, not a
  destination. The contract has no way to say that a route repeats, so a looped patrol looks
  the same as a one-way one. `HOLD` is reported as `WAYPOINT_TYPE_GUARD`.
- Arma keeps waypoints a group has completed. Only the current one and those after it are
  reported, and none once the route is done. A route that repeats is always reported whole.
- `Group.has_task` is true while a waypoint is left to complete or the group is supporting
  another one. So a supporter that has caught up has a task but no waypoints.

## Logging

The addon writes every line with `diag_log`, prefixed `[minerva]`: to the `.rpt` file where
there is one, otherwise to the server console (journald for a Linux dedicated server under
systemd; `journalctl -u <unit> | grep '\[minerva\]'`). It stays quiet while things work, apart
from one stats line a minute and one line per command. Groups are logged by their Minerva id only, never by name, because a
player can give a group their own name; `ListGroups` has the name that belongs to an id:

| Line | When |
| --- | --- |
| `[minerva] gRPC listening on <addr>` | Once, after `start` succeeded. |
| `[minerva] init: world <worldName>, size <worldSize>, sided groups: <n>` | Once, at `postInit` after `sim:info`. Groups spawned later aren't counted, so a low `<n>` here is not an error. |
| `[minerva] locations: <n> published, <a> of them airfields` | Once, at `postInit`. `0` is normal for a map without named places, such as VR. |
| `[minerva] push cycle: <n> groups (of <total> total)` | When a push cycle's group count differs from the last one logged, and always for the first cycle. `<n>` is the west/east/independent/civilian groups, including any without a living member, which are not published; `<total>` is every group, including logic groups (modules, headless clients). `0` means nothing is pushed. |
| `[minerva] push cycle: <n> group pushes failed` | After a cycle in which `<n>` (non-zero) `group:upsert` or `group:remove` calls failed, only if `<n>` differs from the previous cycle's count. Nothing is logged for a clean cycle, so recovery is silent. Pushes made out of band after a kill aren't counted. |
| `[minerva] push stats: <p> pushed, <s> skipped over <c> cycles` | Every 60 s (`STATS_INTERVAL`), at the first push cycle boundary after it elapses; counts the `<c>` whole cycles since the previous line. `<p>` is the `group:upsert` and `group:remove` calls made (failed ones included), `<s>` the turns that needed no call: the group is unchanged, or has no living member and is already removed, so `<p>` + `<s>` is the groups pushed per cycle summed over the `<c>` cycles. Out-of-band pushes after a kill aren't counted. Compare `<s>` with `<p>` to see what dirty-only pushing saves. |
| `[minerva] command: <kind> for <id>: ok` | Every command the addon carried out. `<kind>` is `move`, `search_and_destroy`, `defend_zone`, `patrol`, `support` or `stop`, and `<id>` the group's Minerva id. |
| `[minerva] command: <kind> for <id>: failed, <reason>` | Every command the addon refused. Commands the server refuses itself (an unknown group or zone, an unsupported kind) never reach the addon and are not logged. |
| `[minerva] support: <a> follows <b> (type: <support_type>)` | When a Support command is carried out. `<a>` and `<b>` are group ids. |
| `[minerva] support: <a> stopped following <b>: a group is gone` | When a Support ends because either group has no living member. Not logged when another command ends it. |
| `[minerva] call '<function>' failed: errcode <e> (<name>), retcode <r>, result: <text>, args: <args>` | Every failed extension call, the cause behind the failure count above. `<args>` is the call's arguments as SQF serialized them (`str`), cut off at 400 characters, with the group name in a `group:upsert` replaced by `<redacted>`. Not throttled: a call that always fails logs once per attempt, i.e. up to once per group per second for `group:upsert`. |

`<e>` is the engine's error code: `101` (`SYNTAX_ERROR_WRONG_PARAMS_SIZE`), `102`
(`SYNTAX_ERROR_WRONG_PARAMS_TYPE`) and `201` (`PARAMS_ERROR_TOO_MANY_ARGS`) are named, any
other non-zero code is shown as `unmapped`, and `301` is not treated as a failure. `<r>` is the
extension's return code (from `arma-rs`): `1` unknown command, `2N` wrong number of arguments
(`N` were sent), `3N` argument number `N+1` couldn't be parsed, `9` the command returned an
error, in which case `<text>` is its message (e.g. `minerva: not started`, `unknown side: LOGIC`).
A failed call returns `nil` to SQF.

## Coordinates and time

- The origin is the map's south-west corner. `SimulationInfo.world_bounds` runs from 0 to Arma's
  `worldSize` on both axes, and `world_size` is `worldSize` for both `x_meters` and `y_meters` --
  the current adapter doesn't distinguish a non-square map. `sim:info` fails, and is logged, if
  the size is not positive.
- `SimulationInfo.geo_reference` is never set: Arma maps are not laid out on a known projection.
- `simulation_start_sim_time` and `SimulationStateUpdate.simulation_time` are derived
  from Arma's `date` array, which has no seconds component, so both are truncated to the
  minute. `simulation_start_real_time` is not: it's `SystemTime::now()` at `sim:info`
  time, wall-clock, full second precision.

- `Orientation.direction` is `getDir` and `Velocity` is `velocity`, both already relative to the
  map grid.
- `Weather.wind_direction` is computed from Arma's `wind` vector, whose components are positive
  for wind blowing *to* the east and north, so it is the direction the wind blows towards, as
  the contract asks, between -π and π. `windDir` is not used.

## Readiness and loadout

- `ammo_state` is always `1`: there's no generic "ammo fraction" command for a mixed
  group, so no ammo model exists yet.
- `fuel_state` averages `fuel` over tracked vehicles (`1` if there are none) and
  `health_state` averages `1 - damage` over every tracked unit; a
  wrecked vehicle with an unhurt crew pulls the group's health down, not just its fuel.
- `UnitState.loadout` is never populated.

## Commands

- `SimulationInfo.supported_commands` lists every command kind: `MOVE`,
  `SEARCH_AND_DESTROY`, `DEFEND_ZONE`, `PATROL`, `SUPPORT` and `STOP`.
- Every command replaces what the group was doing: its waypoints are deleted, whoever placed
  them (Minerva, the mission or a Zeus), and a running Support ends. A command that fails
  leaves the old orders in place.
- A command for a group with no living member fails with `group has no living member`, or with
  the server's `unknown group` once the group has been removed.
- `COMMAND_RESULT_SUCCESS` means the addon found the group and placed the order's waypoints.
  Arma does not say whether a group accepts a waypoint, so there is no engine acknowledgement
  behind it.
- The addon does not check whether an order has timed out before it carries it out. Arma hands
  orders over once per frame, so if the game stalls or is paused for longer than the 5 s
  timeout, the order is carried out when it resumes, after the client got
  `timeout: outcome unknown`. The late acknowledgement is ignored. Without such a stall an order
  is carried out, or refused, within a frame or so.
- `Move`/`SearchAndDestroy`/`Patrol` place normal `"MOVE"`/`"SAD"` waypoints. A present `z` in a
  `CommandTarget` is placed as an exact ASL altitude (`addWaypoint` with a radius of -1).
- A target with no `z` is placed at the surface, unless the group is flying: its leader is aboard
  an aircraft that the group itself crews and that is more than 5 m up. Then the waypoint gets the
  aircraft's current height above the ground or sea, applied at the target, and at least 100 m
  (Arma's default flying altitude). The same goes for a `DefendZone` by zone id and for each leg
  of a `Support`. Passengers and parachutists get the surface. The altitude an AI pilot actually
  keeps between waypoints is set by Arma's `flyInHeight`, which no command changes.
- `DefendZone` places one `"HOLD"` waypoint: the group moves there and stays until its next
  command, so `Group.has_task` stays true. The other candidates do not hold: a `"GUARD"`
  group leaves to meet enemies its side reports elsewhere, and `"SENTRY"` ends at the first
  enemy seen. The group's behaviour and combat mode are not changed, since they would
  outlast the command; whether it opens fire is up to how the mission set it. It does not
  garrison buildings or man static weapons. The server turns a zone id into a position (see
  [`contract.md`](contract.md)); valid ids are those of `ListLocations`.
- `Support` sends the supporter to about 15 m from the supported group's leader with a
  `"MOVE"` waypoint. The addon checks every 5 s, and sends it again when that leader is more
  than 25 m from where it was at the last send. It ends when the supporter gets any other
  command, or when either group has no living member; the supporter then still finishes the
  leg it is on. Waypoints that a mission or a Zeus adds to a supporter are deleted by its next
  leg: send `Stop` first. `support_type` is written to the log and otherwise ignored:
  the supporter does not resupply, heal or repair anyone.
- `Stop` deletes the group's waypoints and gives it a `"HOLD"` waypoint where its leader is
  (deleting waypoints alone does not halt an Arma group). It stays until the next command deletes
  it, so the group has a place to stay at and to return to. It is not reported: a stopped group
  has no `waypoints` and no task, though a player or a Zeus can see it on the map. A waypoint that
  a mission adds behind it is reported but does not start, since a `"HOLD"` never completes.
- **`Stop` is not a guarantee.** A group that is not in contact is expected to halt within
  seconds; a moving vehicle overshoots and may come back to the spot, a helicopter is expected to
  hover, and a plane cannot stop and circles. `Stop` does not change the group's rules of
  engagement, so AI that knows of an enemy may still fire, manoeuvre or go after it, attack
  helicopters above all. A client must not take SUCCESS as "out of danger": to get a group away
  from an enemy, send it a `Move`.
- **Groups the server does not run.** A group led by a player, or run by a headless client,
  gets its waypoints from the server as any other does, and its current waypoint is set on the
  machine that runs it. A headless client's AI follows them. A player only sees them; the
  command still returns `COMMAND_RESULT_SUCCESS`, which is what `Group.player_controlled`
  warns about.

## Membership and units

- `Group.name` is `groupId`, the name shown in game (e.g. `Alpha 1-1`). A mission or player
  can rename a group.
- `Group.player_controlled` is `isPlayer` of the group's leader. It is false for a group led
  by AI that has players in it, and for a group whose AI a headless client runs: a headless
  client is not a player leading the group, and its AI follows orders.
- Factions (`SimulationInfo.factions`) are empty unless mission code sets `GVAR(factions)`
  before `postInit` runs (there's no generic way to enumerate "the factions in play" from
  SQF alone).
- `SimulationInfo.engine` is always `arma3`. The extension sets it, so `sim:info`'s SQF
  arguments are unchanged and a mission cannot misreport it.
- Anything of Arma's `Ship` class, which includes boats and swimmer delivery vehicles, is
  reported as `UNIT_CATEGORY_SHIP`.
- A crewed vehicle is reported as a single unit belonging to one deterministic owning
  group (the group of the first real crew seat -- driver, then commander/gunner/turrets),
  not one unit per crew member and not shared between the crew's group and any group
  riding as passengers.

## Locations

`ListLocations` returns the places in the map's own config (`CfgWorlds >> <worldName>`).
They are sent once at `postInit`, before `sim:info`, so the list is complete by the time
`GetSimulationInfo` stops answering `UNAVAILABLE`. Locations a mission or mod creates while
running are not included. There are two kinds:

- **Named places** from `Names`: capitals, cities, villages, `Airport` entries and
  `NameLocal` (other named spots, such as bases or quarries), if they have a name. The `id`
  is the config class name, e.g. `Kavala`. Hills, vegetation and sea names are left out.
- **Airfields**, from the config's runway (ILS) positions: `airfield:main` for the map's
  primary runway and `airfield:<class>` for each entry under `SecondaryAirports`. The config
  does not name them, so `name` is always `Airfield`, and `position` is the ILS point, which
  may be one end of the runway rather than its middle. Most maps, Altis among them, list
  their airfields under `Names` only as `NameLocal`, so the same airfield can appear twice:
  once with its name and once with the `CAPABILITY_AIRPORT` capability.

An id is stable across missions, restarts and servers, but only within one `world_name`.
`position.z` is the ground height, or 0 over water. `CAPABILITY_AIRPORT` is set for airfields
and `Airport` entries; no other capability is ever reported, because the config does not say
what else a place has. `owner` is always unspecified, since Arma has no notion of who holds a
place, and `resources` is always empty.
