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
- `MINERVA_METRICS_ADDR` in the same environment changes the address
  [metrics](metrics.md) are served on, by default `127.0.0.1:9464`.
- `MINERVA_DIAGNOSTICS=1` in the same environment turns on the AI diagnostics log (see below).
  Unset, empty and `0` mean off. Any other value is logged as a failed `diagnostics` call and
  leaves it off. It is read once per mission start.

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
systemd; `journalctl -u <unit> | grep '\[minerva\]'`, with `--user` for a user unit). It stays
quiet while things work, apart from one stats line a minute and one line per command. Groups are
logged by their Minerva id only, never by name, because a player can give a group their own name; `ListGroups` has the name that belongs to an id:

| Line | When |
| --- | --- |
| `[minerva] gRPC listening on <addr>` | Once, after `start` succeeded. |
| `[minerva] metrics on http://<addr>/metrics` | At every mission start, after the line above. If metrics are not served, or not on the configured address, there is a failed `metrics` call with the reason instead; nothing else is affected. |
| `[minerva] init: world <worldName>, size <worldSize>, sided groups: <n>` | Once, at `postInit` after `sim:info`. Groups spawned later aren't counted, so a low `<n>` here is not an error. |
| `[minerva] locations: <n> published, <a> of them airfields` | Once, at `postInit`. `0` is normal for a map without named places, such as VR. |
| `[minerva] push cycle: <n> groups (of <total> total)` | When a push cycle's group count differs from the last one logged, and always for the first cycle. `<n>` is the west/east/independent/civilian groups, including any without a living member, which are not published; `<total>` is every group, including logic groups (modules, headless clients). `0` means nothing is pushed. |
| `[minerva] push cycle: <n> group pushes failed` | After a cycle in which `<n>` (non-zero) `group:upsert` or `group:remove` calls failed, only if `<n>` differs from the previous cycle's count. Nothing is logged for a clean cycle, so recovery is silent. Pushes made out of band after a kill aren't counted. |
| `[minerva] push stats: <p> pushed, <s> skipped over <c> cycles` | Every 60 s (`STATS_INTERVAL`), at the first push cycle boundary after it elapses; counts the `<c>` whole cycles since the previous line. `<p>` is the `group:upsert` and `group:remove` calls made (failed ones included), `<s>` the turns that needed no call: the group is unchanged, or has no living member and is already removed, so `<p>` + `<s>` is the groups pushed per cycle summed over the `<c>` cycles. Out-of-band pushes after a kill aren't counted. Compare `<s>` with `<p>` to see what dirty-only pushing saves. |
| `[minerva] command: <kind> for <id>: ok` | Every command the addon carried out. `<kind>` is `move`, `search_and_destroy`, `defend_zone`, `patrol`, `support` or `stop`, and `<id>` the group's Minerva id. |
| `[minerva] command: <kind> for <id>: failed, <reason>` | Every command the addon refused. Commands the server refuses itself (an unknown group or zone, an unsupported kind) never reach the addon and are not logged. |
| `[minerva] support: <a> follows <b> (type: <support_type>)` | When a Support command is carried out. `<a>` and `<b>` are group ids. |
| `[minerva] support: <a> stopped following <b>: a group is gone` | When a Support ends because either group has no living member. Not logged when another command ends it. |
| `[minerva] follower: <action> t=<s> g=<group> veh=<vehicle> dlead=<m> kicks=<n> moved=<m> dir=<way>` | When a vehicle that stalled behind its leader is kicked, handed back or given up (see Commands). `<action>` is `kick`, `hand_back` or `give_up`, `t` the mission time in seconds, `g` and `veh` are ids, `dlead` the distance to the leader's vehicle in meters, `kicks` how many kicks in a row the vehicle got in that place, and `moved` how many meters it is from where it was last kicked (`0` for a kick). `dir` is which way the kick sent it, or for the other two actions the latest kick did: `toward`, `back`, `left`, `right` or `far`, or `leader` if it was to the leader's position for want of a usable point. |
| `[minerva] diag: ...` | Only with `MINERVA_DIAGNOSTICS=1`, see AI diagnostics. |
| `[minerva] call '<function>' failed: errcode <e> (<name>), retcode <r>, result: <text>, args: <args>` | Every failed extension call, the cause behind the failure count above. `<args>` is the call's arguments as SQF serialized them (`str`), cut off at 400 characters, with the group name in a `group:upsert` replaced by `<redacted>`. Not throttled: a call that always fails logs once per attempt, i.e. up to once per group per second for `group:upsert`. |

`<e>` is the engine's error code: `101` (`SYNTAX_ERROR_WRONG_PARAMS_SIZE`), `102`
(`SYNTAX_ERROR_WRONG_PARAMS_TYPE`) and `201` (`PARAMS_ERROR_TOO_MANY_ARGS`) are named, any
other non-zero code is shown as `unmapped`, and `301` is not treated as a failure. `<r>` is the
extension's return code (from `arma-rs`): `1` unknown command, `2N` wrong number of arguments
(`N` were sent), `3N` argument number `N+1` couldn't be parsed, `9` the command returned an
error, in which case `<text>` is its message (e.g. `minerva: not started`, `unknown side: LOGIC`).
A failed call returns `nil` to SQF.

### AI diagnostics

An opt-in log for finding out why a group does not carry out an order, on a server where nobody can
open a debug console. It is off by default, and then registers and computes nothing; all that is
left is one check per command. When it is on, it only reads the game's state, and nothing about it
is visible over gRPC. To turn it on for a server under systemd, add a line next to the listen
address and restart the server:

```ini
[Service]
Environment=MINERVA_LISTEN_ADDR=0.0.0.0:50052
Environment=MINERVA_DIAGNOSTICS=1
```

`[minerva] diag: on, every 10 s` confirms it. Remove the line and restart to turn it off. The lines
hold ids and class names, never the name of a group, unit or player:

| Line | When |
| --- | --- |
| `[minerva] diag: unit t=<s> why=<why> g=<group> u=<unit> ...` | One per living member of a group. `why=tick`: every 10 s, for each group with a waypoint left to complete or a running Support, but not for a stopped one. `why=before:<kind>` and `why=after:<kind>`: for a commanded group, just before the command changes its orders and 2 s later. A Support that is refused because the supported group is gone has both too. |
| `[minerva] diag: route t=<s> g=<group> ordered=<n> placed=<p>` | One per `Move`, `SearchAndDestroy`, `DefendZone` and `Patrol` carried out. `<n>` is the number of points ordered and `<p>` the number of Arma waypoints the group has for them, including the `CYCLE` that ends a looped patrol. Not capped. |
| `[minerva] diag: kill t=<s> id=<id> type=<class> tracked=<n> leaders=<group>@<m>,...` | Whenever Arma reports something killed, with the distance in meters to the leader of each of the `<n>` groups that `why=tick` covers, `-` if there are none. At most 20 groups are listed. |
| `[minerva] diag: cap t=<s> kind=<kind> omitted=<n>` | At the end of a 10 s interval in which `<n>` lines were left out. `<kind>` is `tick`, `command` or `kill`. |

A unit line continues with these fields, separated by spaces. Spaces inside a value become `_`, and `-`
is an empty value:

| Field | Meaning |
| --- | --- |
| `t` | Mission time in seconds. It stands still while the game is paused. |
| `lead` | `1` for the group's leader. |
| `local` | `<1 or 0>/<owner>`: whether this server runs the unit's AI, and the network id of the machine that does. |
| `wp` | `<currentWaypoint>/<count>`. Arma counts the implicit start waypoint 0, so `1/2` is a group on its only order, and equal numbers mean the route is done. |
| `sup` | `1` while the group is supporting another one. |
| `cmode`, `smode`, `form` | The group's `combatMode`, `speedMode` and `formation`. |
| `beh`, `cmd`, `ready`, `stopped` | The unit's `behaviour`, `currentCommand`, `unitReady` and `stopped`. |
| `dest` | `expectedDestination` as `<x>,<y>:<planning mode>`, or `remote`: Arma only knows it where the unit is local. |
| `pos` | Where the unit is, as `<x>,<y>`. |
| `v` | Speed forwards in m/s, of the vehicle if the unit is in one; negative in reverse. |
| `dlead` | Meters to the leader. |
| `veh`, `drv`, `cmdr` | The vehicle as `<id>:<class>`, `-` on foot; whether the unit is its driver; whether it is its `effectiveCommander`, whom the driver obeys. |
| `canmove`, `fuel` | `canMove` and `fuel` of the vehicle. On foot, `canmove` is the unit's own and `fuel` is `-`. |
| `life` | `lifeState`. |
| `atgt`, `etgt` | Assigned target and the target being engaged (`getAttackTarget`): `0`, or `1@<meters>`. `atgt` is `remote` where the unit is not local. |

A unit line is about 300 characters. A group of four vehicles with crews of three takes 12 lines
per 10 s, about 1.3 MB an hour. The volume is capped at 60 `tick`, 60 `before`/`after` and 20
`kill` lines per 10 s, at most about 15 MB an hour however large the mission. When
the cap applies, the groups commanded last come first, so a mission with many patrols of its own
does not hide the group being tested. A group that a `DefendZone` holds in place keeps its task and
is logged until its next command; send it a `Stop` to end that. The meaning of combinations of values is in
[`in-game-testing.md`](in-game-testing.md#open-investigations).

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
  `health_state` averages `1 - damage` over every tracked unit, i.e. over the units the group
  currently reports; a damaged vehicle with an unhurt crew pulls the group's health down, not just
  its fuel.
- **Losses do not lower `health_state`.** Dead members are no longer reported, so they leave the
  average: a squad with one unhurt survivor is at `1`. On foot the loss shows as a shorter `units`
  list. Inside a vehicle it does not show at all: when infantry mounts a vehicle its own group
  crews, the group drops to that one unit, whose health is the vehicle's damage alone. Wounded and
  dead passengers and crew only become apparent when the survivors dismount.
- `UnitState.loadout` is never populated.

## Commands

**No command reliably gets an aircraft away from an enemy.** Neither `Stop` nor `Move` changes what
Arma's AI does on contact; the points on `Stop` and `Move` below have what was seen in live tests.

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
- **Followers that stall are kicked: an experiment.** In groups of several vehicles, followers were
  seen to stop within a minute of an order and stay hundreds of meters behind their leader. The cause
  is not known. In the one live run so far, the first kick in a place got the vehicle more than 20 m away
  in 17 of 22 cases. After a `Move`,
  `SearchAndDestroy`, `Patrol` or `DefendZone` the addon checks the group's vehicles every 5 s. One
  that has moved less than 5 m in 45 s, all that time more than 75 m from the leader's vehicle, gets an
  order of its own (`doMove`) to a point 50 m towards the leader. Once it is 20 m from where it was, or
  after 20 s, it is told to follow the leader again (`doFollow`).
  - A vehicle is kicked at most once every 60 s. If it stalls again within 20 m of where it was last
    kicked, that counts as another kick in a row, and after five it is left alone until the group's next route
    command. If it stalls farther away than that, the count starts over.
  - Each kick in a row goes another way: the first 50 m towards the leader, the second 50 m
    directly away from the leader, the third and fourth 50 m to the left and to the right as seen looking
    towards the leader, and the fifth 100 m towards the leader. In that live run all kicks went
    50 m towards the leader, and the second to fifth in a place got the vehicle away in none of 8 cases. The two
    vehicles that were given up moved 0 to 8 m per kick, as if something blocked the way.
    The new directions have not been tried in the game.
  - A point on water (on land, for a ship) is not usable. The second to fourth kick then take the next of
    their three points that is, so a later kick can go the same way again. If there is none, and for the
    first and fifth kick at once, the vehicle is sent to where the leader is. If that is not usable
    either, nothing is done until something is.
  - It covers land vehicles and ships that the group crews, with a living driver, and able to move.
    It leaves out the leader's vehicle, aircraft, men on foot, vehicles that a player drives or
    commands, groups that a player leads, and vehicles whose AI another machine runs.
  - It goes on after the leader has arrived and the task is over, since followers may still be far
    behind. It ends when the route is done and each of these vehicles is within 75 m of the leader or was given up. For
    a `DefendZone` and a looped patrol, whose routes are never done, it ends with the next command.
  - `Stop`, `Support` and any other command end it at once. A vehicle that was kicked just before
    still drives to its point, and Arma then has it return to formation.
  - It does not look at why a vehicle stands still. One that halts to fight, or whose place in the
    formation is more than 75 m from a halted leader, is kicked as well.
  - Clients do not see any of it: the group's waypoints and task stay as ordered. The log has a line for
    each step (see Logging).
- A Move to a point in open water is accepted for a group that cannot swim or sail there. It ends
  early, at the shore: in a live test the leader stopped about 130 m short of the target. The order
  is then over, as if the group had arrived.
- A target with no `z` is placed at the surface, exactly at the requested x and y (also with a
  radius of -1). The surface is the ground, or sea level over water; roofs and decks do not count.
  The exception is a flying group: its leader is aboard an aircraft that the group itself crews
  and that is more than 5 m up. Then the waypoint gets the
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
- **`Stop` without an enemy in contact holds.** Ground groups halt and stay, though a moving vehicle
  overshoots and may come back to the spot, and a helicopter hovers. A plane cannot stop and is
  expected to circle; that has not been tested.
- **`Stop` with an enemy in contact does not hold a helicopter.** It does not change the group's
  rules of engagement, and Arma's AI puts the contact first. In live tests armed and unarmed
  helicopters with an enemy 0.85 to 2.3 km away flew on, attacking or evading, and all three were
  shot down within 15 to 35 s. The one ground group tested, infantry with an IFV, did hold: it
  stayed 786 m from the enemy without firing, and moved 25 m when it was attacked.
- **`Move` is no reliable way out either.** A helicopter given a plain `Move` abandoned it by itself
  to attack enemies about 2 km away. No command makes an aircraft disengage, so keep it
  away from enemies in the first place. A client must not take `COMMAND_RESULT_SUCCESS` for either
  command as "out of danger".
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
