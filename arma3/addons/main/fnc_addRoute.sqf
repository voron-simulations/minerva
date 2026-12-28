#include "script_component.hpp"
/*
    Gives a group whose orders have been cleared the waypoints of a new route
    and starts it. Legs that are too long for one piece get MOVE waypoints in
    between ("vias"), because groups of vehicles were seen not to set off on
    some orders and long legs are the suspect. Whether this helps is not known.

    How many vias and where is decided in Rust (src/route.rs), which can be
    tested. What is left to do here needs the game: the kind of group, and what
    is water.

    A via is known by its waypoint name. It is not reported to clients, see
    fnc_pushGroup.

    Params:
        _group - GROUP
        _stops - ARRAY of [position, placementRadius, waypointType], at least
                 one; the first two as for addWaypoint
        _loop  - BOOL, whether to go back to the first stop after the last one
*/
params ["_group", "_stops", ["_loop", false, [false]]];

// Only vehicles the group itself crews: passengers are not the ones moving.
private _isOwn = {!isNull _this && {([_this] call FUNC(vehicleOwner)) isEqualTo _group}};
private _leader = leader _group;
private _isNaval = (objectParent _leader) isKindOf "Ship" && {(objectParent _leader) call _isOwn};
// Aircraft do not look for a way across the terrain, so there is nothing to
// help them with, on the ground or in the air. A parachute is Air too, but who
// hangs from it goes on by foot.
private _hasAircraft = (units _group) findIf {
    private _vehicle = objectParent _x;
    alive _x
        && {_vehicle isKindOf "Air"}
        && {!(_vehicle isKindOf "ParachuteBase")}
        && {_vehicle call _isOwn}
} >= 0;

// One list of vias per leg: to each stop, then back to the first one.
private _legs = [];
if (!_hasAircraft) then {
    private _answer = ["route:split", [
        (getPosASL _leader) select [0, 2],
        _stops apply {(_x select 0) select [0, 2]},
        _loop
    ]] call FUNC(call);
    // Better the order as it was given than none, if the call failed.
    if (!isNil "_answer") then {_legs = parseSimpleArray _answer};
};

private _dropped = 0;
private _fnc_addVias = {
    params ["_leg"];
    {
        // Left out rather than moved to the nearest shore: that can be a
        // detour, and the engine can find its own way across the longer gap.
        if ((surfaceIsWater _x) isEqualTo _isNaval) then {
            ([_group, _x select 0, _x select 1] call FUNC(targetPosition)) params ["_pos", "_radius"];
            private _via = _group addWaypoint [_pos, _radius, -1, VIA_WAYPOINT_NAME];
            _via setWaypointType "MOVE";
            // Wide, so that the group passes through instead of forming up.
            _via setWaypointCompletionRadius VIA_COMPLETION_RADIUS;
        } else {
            _dropped = _dropped + 1;
        };
    } forEach (_legs param [_leg, []]);
};

{
    _x params ["_pos", "_radius", "_type"];
    [_forEachIndex] call _fnc_addVias;
    (_group addWaypoint [_pos, _radius]) setWaypointType _type;
} forEach _stops;

if (_loop) then {
    [count _stops] call _fnc_addVias;
    // CYCLE redirects the group to the *nearest* waypoint in the list; placed
    // at the last point it would coincide with the final MOVE just added
    // above, so "nearest" resolves to that same waypoint and the patrol
    // degenerates into looping on just the last point. Placing it at the first
    // point instead (with the same radius, so it lands on exactly the same
    // spot) makes it resolve to that point's waypoint, so the whole route
    // repeats, without the vias on the way from where the group was.
    (_stops select 0) params ["_pos", "_radius"];
    (_group addWaypoint [_pos, _radius]) setWaypointType "CYCLE";
};
[_group] call FUNC(startRoute);

if (GVAR(diagnostics)) then {
    diag_log format [
        "[minerva] diag: route t=%1 g=%2 ordered=%3 placed=%4 dropped=%5",
        time toFixed 1,
        _group call BIS_fnc_netId,
        count _stops,
        // Without the implicit start waypoint, which is not the command's.
        (count waypoints _group) - 1,
        _dropped
    ];
};
