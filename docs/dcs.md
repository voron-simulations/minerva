# DCS World adapter

[`contract.md`](contract.md) defines what any client may rely on. This document covers what is
specific to the DCS World adapter (`dcs/`).

> **Built, not flown.** The adapter has never run inside DCS. All its tests run against a mock
> written from public API documentation. There is no Windows build and no installer yet, so it
> cannot be installed. The [live checklist](#live-checklist) lists what has to be tried first.

## How it works

DCS only shows mission state to Lua code inside the mission. The adapter is a native Lua module
that runs the gRPC server, and two scripts that load it:

- The **mission script** is loaded by one line in DCS's own `MissionScripting.lua`, above the
  block that takes `require` and `lfs` away from missions. Every 100 ms it fetches waiting
  orders, applies them, and reads some of the groups. A DCS update overwrites
  `MissionScripting.lua`, and the line with it.
- The **hook script** runs as long as DCS does. It keeps the module loaded between missions and
  reports when a mission ends.

The server starts with the first mission and stays up until DCS exits. When a mission ends, or
the next one starts, clients see a reset as described in the contract: groups are removed,
`GetSimulationInfo` returns `UNAVAILABLE` until the next mission runs, and orders not yet
carried out fail with `cancelled: outcome unknown`. All removals are sent at once, so in a large
mission a slow subscriber may be aborted at that point and has to resubscribe.

## Configuration

`minerva-config.lua` in `Saved Games\<DCS variant>\Scripts\Minerva\` can set the address to
listen on:

```lua
listen_address = "0.0.0.0:50051"
```

Without the file the address is `127.0.0.1:50051`. A non-empty `MINERVA_LISTEN_ADDR` environment
variable overrides both. A file or an address that cannot be parsed keeps the server from
starting. The configuration is read when a mission loads, but a server that is already running
keeps its address.

The server has no authentication: whoever can reach the address can command units.

Problems are written to `dcs.log`, prefixed with `[minerva]` (`MINERVA` for the hook). Each is
logged once per mission. If the server cannot start, e.g. because the port is taken, the
adapter tries again every 10 seconds.

## State

Groups are read in sweeps, spread over ticks of 100 ms. A sweep takes one to two seconds, and
longer if reading at that pace would cost the simulation more than about 2 ms per tick. That
figure is a target for reading groups and airbases, based on what they cost so far, not a limit
on a whole tick. It leaves out:

- listing what there is, which takes one tick per side and one for the airbases, each with a
  single call to DCS
- carrying out orders, at most 8 per tick. Every other tick with orders reads nothing.
- the start of a mission, when all airbases and unit positions are read at once

No more than 64 groups are published or removed per tick, nor within 50 ms of real time when
DCS runs faster than that. The end of a mission is the exception described above.

A group that cannot be read, or has a value that makes no sense, keeps its last state until it
can be read again. The problem is logged, and other groups are not affected. An airbase like
that is left out.

| Contract | DCS |
| --- | --- |
| `Position` | `x` is DCS's `z` (east), `y` its `x` (north), `z` its `y` (up). To 0.1 m. |
| `Orientation.direction` | From the unit's forward vector, to 0.1°. Pitch and roll are not reported. |
| `Group.id`, `Group.name` | The group's name, which DCS uses as its key. |
| `Unit.id` | The unit's name. |
| `side` | Red is `OPFOR`, blue `BLUFOR`, neutral `INDEPENDENT`. |
| `Unit.category` | From the group's category. Ground units are `INFANTRY` if they have DCS's `Infantry` attribute, otherwise `VEHICLE`. Trains are `VEHICLE`. |
| `fuel_state` | Mean over an aircraft group, where full internal tanks or more count as 1. Always 1 for others: DCS has no fuel model for them. |
| `health_state`, `HealthState.health` | Current life divided by initial life, for a group the mean over the units that are left: a group that lost 9 of 10 tanks is at 1 if the last one is intact. Burning vehicles and ships are at 0 until they explode. |
| `ammo_state` | Always 1. |
| `player_controlled` | A player controls the group's first unit in play, which counts as its leader. |
| `waypoints`, `has_task` | What is left of the last route given through Minerva. DCS does not tell scripts about routes, so those from the mission editor or other scripts are not reported, nor is it noticed when a script changes the group's orders. |
| `Location` | Airdromes, with `CAPABILITY_AIRPORT`, and helipads and FARPs without capabilities. The owner is unspecified while an airbase is contested. Refreshed every 10 s. Ships that aircraft can land on are groups, not locations. |
| `simulation_time` | The mission's date and clock, in the map's local time but encoded as if it were UTC. |
| `time_acceleration` | Always 1, also while DCS runs faster. |
| `Weather` | Wind 10 m above the first airbase. `overcast` is always 0. |
| `world_bounds` | A box around all airbases and all units at mission start, plus 100 km, rounded outwards to 10 km. DCS does not tell scripts how large a map is. |
| `geo_reference`, `factions`, `loadout` | Not set. |

Bytes in names that are not valid UTF-8 are shown as `\xNN`. Groups that are activated later
appear once they are active. A group's first unit in play stands for the group wherever one
position is needed.

## Commands

`MOVE`, `PATROL` and `STOP` are supported; the server refuses the others.

| | Move, Patrol | Stop |
| --- | --- | --- |
| Ground | Off-road route at 10 m/s | `Hold` task and `StopRoute` command |
| Ship | Route at 10 m/s | Route with speed 0 |
| Plane | Route at 150 m/s that ends in an orbit | Orbit at its position and altitude |
| Helicopter | Route at 50 m/s that ends in an orbit | Orbit at its position and altitude |
| Train | Refused | Refused |

- `SUCCESS` means that the group was checked and DCS took the task without raising an error. DCS
  gives no acknowledgement and can drop a task silently.
- An aircraft target without `z` is flown to at the current altitude, but at least 300 m above
  the ground at the target. The terrain on the way is not considered.
- An order is refused if the group is gone or first appeared less than 2 s ago: DCS can crash
  when a group gets a task right after it spawned.
- An order is also refused if a player is anywhere in the group, even if `player_controlled` is
  false because the player does not lead it.
- `MOVE` and `PATROL` are refused while the first aircraft of a group is on the ground. It
  would need a route that begins with a takeoff, and one placed as uncontrolled also a `Start`
  command. The adapter sends neither.
- `STOP` for an aircraft on the ground drops its route and clears its task with `resetTask`.
- A route has at most 100 waypoints. Longer ones are refused.
- A looped patrol is given to the group again each time it nears the last waypoint, but not
  within 10 s of the last time. It ends if the group is then refused for one of the reasons
  above. A loop over one waypoint is a move.
- A looped patrol is refused if all its waypoints are within the distance below of the first,
  since the group would always count as having finished it.
- A waypoint counts as reached within 100 m for ground groups, 500 m for ships and helicopters
  and 3 km for planes.
- An order fails if its tasks are not ready 1 s before the command times out. This is checked
  when the order is picked up and again right before DCS gets the tasks. An order reported as
  timed out can therefore only have been carried out if DCS took longer than that second to
  accept the tasks. This matters while the mission is paused, which a server may do whenever no
  player is connected.

## Unconfirmed facts about DCS

The adapter relies on these. The documentation either does not mention them or contradicts
itself.

| Assumption | If it is wrong |
| --- | --- |
| `timer`, `world` and `env` exist while `MissionScripting.lua` runs | Nothing starts; `dcs.log` may stay silent |
| `require`, `package.cpath` and `lfs` work above the sanitise block and in hooks | Nothing starts |
| Hooks can log with `log.write` and `log.ERROR`; `onSimulationStop` is called at the end of every mission | The reset happens when the next mission starts instead |
| Both Lua environments share one copy of the module | Each has a server of its own, or the second fails to bind |
| `ComboTask` holds its tasks in `params.tasks`, as exported missions show (its own wiki page has them directly in `params`) | Aircraft do not orbit at the end of a route |
| `Turning Point` is a valid `action`. The documented turn methods are only `Fly Over Point` and `Fin Point` | Aircraft and ships ignore or misread the route |
| `ETA`, `ETA_locked` and `speed_locked` with these values make the group keep the given speed | Groups move at the wrong speed |
| The first point of a new route may be the group's own position | Groups turn back or skip a waypoint |
| `Hold` followed by `StopRoute` halts a ground group for good, and `StopRoute` with `false` releases it | Stop or the next Move has no effect |
| `resetTask` makes an aircraft on the ground stay there, also one that is taxiing | Stop reports success, but the aircraft goes on with its earlier route |
| A ship stops when its route has one point and speed 0 | Ships drift on |
| A group's first unit is its leader, also after losses | Patrols lose track of where the group is |
| `isActive` is false for all units of a group not yet activated, and dead units fail `isExist` | Groups appear too early, or reading them fails |
| `Group.getByName` returns nothing, or an object whose `isExist` is false, for a dead group | A refusal has the wrong reason |
| Every spawn raises `S_EVENT_BIRTH`, with the unit as its initiator | A group that reuses a name can get a task too early |
| `getWind` points to where the wind blows, in m/s, and `getVelocity` is in m/s | Wrong wind or velocity |
| `land.getHeight` over water is 0 or the sea floor | Aircraft fly too low over water |
| The game process holds a `lua.dll` that exports the Lua 5.1 API | The module does not load |
| Nothing unloads the module while the server's threads run. The hook keeps it loaded; nothing else does | Without a working hook script DCS can crash when a mission ends |
| `os.clock` counts real time, as it does with Microsoft's C library | The pace of reading does not adapt |
| An error raised in a timer or event callback ends only that callback | None expected; the scripts catch their own |

The 2 second rule and the behavior of paused servers come from experience reports; the
documentation only says that some delay is needed.

## Open work

- **Windows build.** By default `mlua` links to `lua51.dll` on Windows, while DCS is believed to
  ship `lua.dll`. `LUA_LIB_NAME` sets the name at build time.
- **Keeping the module loaded.** The module should pin itself in the process, so that unloading
  it does not depend on the hook script.
- **Installer.** The line in `MissionScripting.lua` has to be `pcall(dofile, path)`. A plain
  `dofile` raises an error if the file is missing, which would skip the sanitise block.
- **Takeoff.** Routes for aircraft on the ground.

## Live checklist

Run these in order in a single-player mission with a ground group, a plane, a helicopter, a
ship and a player-flown aircraft, then on a dedicated server.

1. **Installation.** `dcs.log` shows `[minerva] gRPC listening on <address>` after the mission
   has loaded and no other `[minerva]` line.
2. **Load order.** If it does not, check whether the script stopped because `timer` was not
   available yet when it was loaded.
3. **Sanitising.** `os`, `io` and `lfs` are still `nil` for a mission script.
4. **Positions and headings.** Compare several units, at least one of them west or south of the
   map's origin, with the mission editor.
5. **Bounds.** `world_bounds` contains every entry of `ListLocations`.
6. **Ground group.** Move; Stop on the way; Move again; looped Patrol for two laps; Stop.
7. **Ship.** The same.
8. **Plane.** Move without and with `z`; it orbits at the target. Looped Patrol for two laps.
   Stop. Order a parked plane to move, which is refused. Stop it while it taxis; it stays on
   the ground.
9. **Helicopter.** The same.
10. **Player.** An order to the player's group is refused.
11. **Fresh group.** Spawn a group from a script and order it to move at once. The order is
    refused, and works a few seconds later.
12. **Pause.** Send an order while the mission is paused. It fails with
    `timeout: outcome unknown` and is not carried out after resuming. Repeat on a dedicated
    server that paused because it is empty.
13. **Restarts.** Restart the mission five times. The server answers after each, on the same
    address, without groups from earlier missions.
14. **Multiplayer client.** Join a server from a PC that has the adapter installed. Check
    whether `dcs.log` shows the mission script running and a port being opened there, which
    should not happen.
15. **Without the hook.** Remove the hook script and end a mission. Note whether DCS crashes.
16. **Load.** In the largest mission available, compare the frame rate with and without the
    adapter, and measure how long a tick takes.
