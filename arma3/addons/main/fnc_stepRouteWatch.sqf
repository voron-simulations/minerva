#include "script_component.hpp"
/*
    Looks after the followers of one group on a route: has the extension decide
    which of its vehicles to kick, to hand back to the formation or to give up
    on (src/followers.rs, which can be tested), and does that.

    Params:
        _groupId  - STRING
        _group    - GROUP with a living member
        _memories - HASHMAP, vehicle netId -> [what the extension wants to be
                    told about it next time, the unit the last kick went to,
                    which way that kick sent it]
        _elapsed  - NUMBER, seconds since the last step
*/
params ["_groupId", "_group", "_memories", "_elapsed"];

private _leader = leader _group;
// Where a player's vehicles wait is up to the player.
if (isPlayer _leader) exitWith {};
private _leaderVehicle = vehicle _leader;

// Whom to order. The driver AI listens to the effective commander
// (https://community.bistudio.com/wiki/effectiveCommander), so an order to the
// driver alone could be overruled.
private _fnc_commander = {
    private _commander = effectiveCommander _this;
    [driver _this, _commander] select (alive _commander && {(group _commander) isEqualTo _group})
};

private _vehicles = [];
{
    if (alive _x && {!isNull objectParent _x}) then {
        _vehicles pushBackUnique (objectParent _x);
    };
} forEach (units _group);

private _followers = _vehicles select {
    _x isNotEqualTo _leaderVehicle
        // Leaves out aircraft, and with them parachutes.
        && {_x isKindOf "LandVehicle" || {_x isKindOf "Ship"}}
        && {alive _x}
        && {canMove _x}
        && {alive (driver _x)}
        && {!isPlayer (driver _x)}
        && {!isPlayer (effectiveCommander _x)}
        // doMove and doFollow do nothing to a unit that another machine runs
        // (https://community.bistudio.com/wiki/doMove).
        && {local (_x call _fnc_commander)}
        && {([_x] call FUNC(vehicleOwner)) isEqualTo _group}
};

private _answer = ["followers:step", [
    _elapsed,
    (currentWaypoint _group) >= count waypoints _group,
    (getPosASL _leaderVehicle) select [0, 2],
    _followers apply {
        private _memory = _memories getOrDefault [_x call BIS_fnc_netId, [[], objNull, ""]];
        [(getPosASL _x) select [0, 2], _memory select 0]
    }
]] call FUNC(call);
if (isNil "_answer") exitWith {};
(parseSimpleArray _answer) params ["_isOver", "_steps"];

{
    _x params ["_action", "_number", "_moved", "_ways", "_memory"];
    private _vehicle = _followers select _forEachIndex;
    private _vehicleId = _vehicle call BIS_fnc_netId;
    (_memories getOrDefault [_vehicleId, [[], objNull, ""]]) params ["", "_ordered", "_direction"];

    private _isDone = true;
    switch (_action) do {
        case "kick": {
            _ordered = _vehicle call _fnc_commander;
            _direction = [_vehicle, _ordered, _leaderVehicle, _ways] call FUNC(kickFollower);
            _isDone = _direction isNotEqualTo "";
        };
        case "hand_back": {
            // A unit that reaches its doMove position returns to formation by
            // itself, one that does not get there stays under that order until
            // a doFollow (https://community.bistudio.com/wiki/doMove, /doFollow).
            // doFollow only works within a group, and the unit may have left.
            if (alive _ordered && {(group _ordered) isEqualTo _group}) then {
                _ordered doFollow _leader;
            };
        };
    };

    // A kick that could not be given is not remembered, so that the next step
    // tries again.
    if (_isDone) then {
        _memories set [_vehicleId, [_memory, _ordered, _direction]];
        if (_action isNotEqualTo "none") then {
            diag_log format [
                "[minerva] follower: %1 t=%2 g=%3 veh=%4 dlead=%5 kicks=%6 moved=%7 dir=%8",
                _action,
                time toFixed 1,
                _groupId,
                _vehicleId,
                (_vehicle distance2D _leaderVehicle) toFixed 0,
                _number,
                _moved toFixed 0,
                _direction
            ];
        };
    };
} forEach _steps;

if (_isOver) then {
    GVAR(routeWatches) deleteAt _groupId;
};
