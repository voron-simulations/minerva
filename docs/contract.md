# Minerva v1 contract

The protobuf definitions in [`proto/minerva/v1`](../proto/minerva/v1) are the wire contract.
This document records what any client and any server implementation may rely
on where a field or stream message alone does not convey it. It says nothing
about a specific adapter (e.g. Arma 3) — see that adapter's own docs for its
behavior within these rules.

## Coordinates and time

- Positions are planar map coordinates in meters: `x` increases to grid east,
  `y` to grid north. Where the origin lies is up to the world, so either may be
  negative. `Position.z` is altitude in meters above sea level (ASL).
- `Velocity` components and `Weather.wind_speed` are meters per second.
- Directions are relative to the map grid, not to true north: grid north is
  the `+y` axis and grid east the `+x` axis. `Orientation.direction` is degrees
  clockwise from grid north. `Velocity.x` points to grid east and `Velocity.y`
  to grid north.
- `Weather.wind_direction` is the direction the wind blows **towards**, in
  radians counterclockwise from grid east; angles that differ by a full turn
  are equal, and it means nothing when `wind_speed` is 0. The wind vector, in
  the axes of `Velocity`, is `wind_speed * (cos, sin)` of it. For the usual
  weather-report bearing the wind comes *from*, in degrees clockwise from grid
  north, take `270 - degrees(wind_direction)` modulo 360.
- `simulation_start_sim_time` and `SimulationStateUpdate.simulation_time` are
  in-simulation Unix timestamps in seconds. `simulation_start_real_time` is a
  wall-clock Unix timestamp in seconds. `time_acceleration` is the
  simulation-time rate relative to real time, as reported by the engine.
  Neither timestamp is guaranteed finer than whole-minute precision.

## World bounds and geo-reference

`SimulationInfo.world_bounds` says which part of the plane the world covers. A
client uses it to frame the map; when it is absent, the server predates the
field and the world spans `[0, x_meters] x [0, y_meters]` of `world_size`. A
server that sends the bounds also sends `world_size`, as their extents
(max − min), for older clients.

The bounds are the area of interest, not a wall. A unit, waypoint or location
may lie outside them, and the server does not reject a command target that
does. A client should offer targets only inside.

`SimulationInfo.geo_reference` gives the projection from planar meters to
WGS 84 latitude and longitude. Without it, or with a `projection` the client
does not know, the client shows no latitude or longitude. Clients derive them
for display only: the API takes and returns planar meters everywhere, and
nothing accepts a latitude or longitude.

Neither changes until a reset.

An older client that reads only `world_size` shows the wrong window,
`[0, world_size]`, for a world whose origin is not its south-west corner. A
click on its map still sends the coordinates it shows, so a command goes where
the client says it does.

## Simulation identity

`SimulationInfo.engine` is a lowercase, stable identifier of the engine (adapter)
that produced the data, e.g. `arma3`; later adapters use their own, such as `dcs` or
`cmo`. A server reports it itself, it is never taken from the simulation. `world_name`
is only unique within one engine (different engines may ship a world with the same
name), so a client selecting engine-specific assets, such as map images, keys them by
`engine` and `world_name` together. An empty `engine` means the server predates the
field; a client should treat the engine as unknown rather than assume one.

## Command targets

`MoveCommand`, `SearchAndDestroyCommand`, `PatrolCommand`, and
`DefendZoneCommand` take a `CommandTarget` (x, y, optional z), not a
`Position`. x/y are always authoritative. A client without a terrain model
(e.g. a flat 2D map) omits `z`, and the server picks the height:

- for a ground or naval group, the surface;
- for an airborne group, a safe flight altitude the server chooses, normally
  the group's current one. Never the ground.

A present `z` is an exact altitude in meters ASL, for a target that isn't
ground-level (e.g. an aircraft's CAP station).

A coordinate that is NaN or infinite, in any target of any command, returns
`INVALID_ARGUMENT`.

## Readiness and loadout

`GroupReadiness.fuel_state`, `ammo_state`, and `health_state` are fractions:
0 is depleted or destroyed and 1 is full or undamaged. `HealthState.health` is
also 1 when undamaged and 0 when destroyed. A server is not required to model
every readiness dimension; an unmodeled one may always report 1.

`LoadoutState` and `Weapon` remain in the schema for consumers, but a server
may not populate `UnitState.loadout`. An absent loadout does not mean the
unit has no weapons.

## Filters and membership

An omitted `side` filter means all sides. A present filter matches the
group's `side`, the location's `owner`, or, for `ListUnits`, the side of the
unit's cached group. `ListUnits.group_id` filters by exact group ID; when both
filters are present, both must match. A unit without a cached group does not
match a `side` filter. An unknown `side` enum value returns `INVALID_ARGUMENT`.

`Group.units` is the group's full current membership; `Unit.group_id` always
equals the containing group's `id`. Membership may change arbitrarily between
updates, and a server may represent several simulation entities as a single
unit (e.g. a vehicle and its crew). `UnitService.ListUnits`/`GetUnit` read the
same underlying state and never disagree with a group's embedded `units`.

## Group name and player control

`Group.name` is the group's human-readable name or callsign, for display only.
It is empty when the engine has none, may change between updates, and need not
be unique; only `id` identifies a group.

`Group.player_controlled` is true when a human player leads the group. Commands
for it are still dispatched and can be acknowledged, but the engine cannot make
a person carry them out, so a client should warn before sending one. It says
nothing about players who are ordinary members of an AI-led group. False means
AI-led, or a server that does not report the field.

## Locations

`Location.id` identifies a named place within the current world and is what
`DefendZoneCommand.zone_id` refers to. `position` is its center. `name` may be
empty. `capabilities` lists only what the server knows, so a missing capability
does not mean the place lacks it, and `owner` is `SIDE_UNSPECIFIED` when the
server has no source for ownership. Such a location is not returned when
`ListLocations` filters by an actual side.

## Commands

`SendCommandRequest` selects one command. The server returns
`INVALID_ARGUMENT` for a missing command or required command data. Any
command may return `COMMAND_RESULT_FAILURE` with a reason, including for one
targeting an unknown group.

A command replaces the orders the group had. Some have rules of their own:

- `DefendZoneCommand` sends the group to an area to hold and guard it. The area
  is `position` when present; `zone_id` is then ignored, and may be empty or
  unknown. Without a `position` it is the center of the location `zone_id`
  names, as a target without `z`. An unknown zone, or one without a position, returns
  `COMMAND_RESULT_FAILURE`. A command with neither field set is malformed and
  returns `INVALID_ARGUMENT`.
- `SupportCommand` makes the supporter move to the supported group and keep
  following it until the supporter gets another command or either group is
  gone. An unknown supported group returns `COMMAND_RESULT_FAILURE`; a group
  told to support itself returns `INVALID_ARGUMENT`. `support_type` is required,
  but what a server does with it is up to that server.
- `StopCommand` halts the group where it is and drops all its outstanding
  orders, including a running Support. It asks the group to halt: an engine's AI
  may still move or fight when it is in contact with an enemy.

`SimulationInfo.supported_commands` lists the `CommandKind`s the server will
dispatch to the engine, so a client offers only commands that can succeed. It
is exactly that set: a well-formed command of any other kind (one that passes
the `INVALID_ARGUMENT` checks above) returns `COMMAND_RESULT_FAILURE` with the
reason `not supported` and never reaches the engine, whichever group or zone it names. An empty list means the server supports no
commands, though a server that predates the field also sends an empty list and
cannot be told apart from one. The list is sorted by enum value without
repeats and does not change while the server runs. Like the rest of
`SimulationInfo` it is unavailable (`UNAVAILABLE`) until the simulation has
reported, so a client that has not read it yet should not conclude that a
command is unsupported. A listed kind can still fail for other reasons, such
as an engine rejection.

For a dispatched command, `COMMAND_RESULT_SUCCESS` means the engine accepted
the order or, where an engine gives no acknowledgement, that the adapter
validated the group and handed the order over without error. It never promises
that the group complies or that the resulting task has finished.

An engine rejection, timeout, or reset returns `COMMAND_RESULT_FAILURE` with a
reason. An adapter must not start an order after its failure was reported. If
it cannot tell whether the order was or will still be carried out, the reason
contains `outcome unknown`, and a client should look at the group's state
before it sends the order again. A failure without those words means the order
was not carried out. The server cannot see what became of an order the engine
did not acknowledge, so a timeout and a reset always report
`timeout: outcome unknown` and `cancelled: outcome unknown`.

## Streams and reset

`SubscribeGroupUpdates` starts with one `upserted` message per cached group
matching the optional `side` filter, followed by changes. `upserted` replaces
the client's view of that group, including its full unit set. `removed_id`
means the client should stop tracking that ID. Group removals are sent to all
subscribers because the ID does not carry a side. If a group changes side,
the server sends a removal for the old membership before an upsert for the
new one. A client may receive a removal for an ID it never tracked; it can
ignore that removal. There is no explicit end-of-snapshot marker, and there
is no update cadence, heartbeat, or minimum rate: an unchanged group may emit
nothing indefinitely, so a client must not infer liveness from timing.

`SubscribeSimulationUpdates` first sends the cached state if one exists,
then sends state changes. An absent `state` message signals a server reset
and clears the client's cached simulation state. On reset, the server also
sends `removed_id` for each cached group. New subscriptions after a reset
have no initial simulation state or groups until the server receives new
data. Neither stream has a reset generation or resumption cursor.

`GetSimulationInfo` returns `UNAVAILABLE` until the simulation has reported at
least once. Info may change across a reset, so a client should re-fetch it
rather than caching it indefinitely.

A subscriber that falls behind its bounded server-side buffer ends the
stream with `ABORTED`; the server does not skip events silently or send a
partial replacement. On `ABORTED` (or any stream error), the client discards
its cached groups or simulation state and resubscribes to rebuild them —
there is no lossless recovery within a single stream.
