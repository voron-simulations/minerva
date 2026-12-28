#include "script_component.hpp"
/*
    Executes a command dispatched by minerva-server, decoded from a
    "minerva"/"command" ExtensionCallback payload: [id, type, groupId, ...],
    see ArmaCommandSink (minerva-arma3's src/sink.rs) for the exact shape
    per type. Always ends with a command:ack.

    Handles every kind ArmaCommandSink declares as supported; the server
    rejects any other before it gets here, so the default case below is only a
    safety net. Add a case here and the kind to the sink's list together.

    Every successful case goes through fnc_clearOrders, which also ends a
    running support, so whatever a group is told last is all it does. A case
    that can fail must do so before that call, to leave the old orders alone.
*/
params ["_id", "_type", "_groupId"];
private _extra = _this select [3];

private _fnc_ack = {
    params ["_id", "_ok", ["_reason", ""]];
    // The only trace of who was ordered to do what: the server logs nothing.
    // By id, as in every log line: a group prints as its name, which a player
    // can set to their own.
    diag_log format [
        "[minerva] command: %1 for %2: %3",
        _type, _groupId, ["failed, " + _reason, "ok"] select _ok
    ];
    ["command:ack", [_id, _ok, _reason]] call FUNC(call);
};

private _group = _groupId call BIS_fnc_groupFromNetId;
if (isNull _group) exitWith {
    [_id, false, "unknown group"] call _fnc_ack;
};
// fnc_pushGroup removes such a group from the server, but a command can arrive
// before the push that does.
if !([_group] call FUNC(hasLivingMember)) exitWith {
    [_id, false, "group has no living member"] call _fnc_ack;
};

// A CommandTarget's z arrives as [] (absent) or [z] (present), since
// callback payloads have no null (see sink.rs's command_target_values).
// Returns [position, placementRadius] for addWaypoint: for an absent z
// fnc_targetPosition picks the height (the surface, unless the group is
// flying); a present z is an exact altitude, for a target that isn't
// ground-level (e.g. an aircraft's CAP station). Both are ASL (matching
// getPosASL) with placementRadius -1, which makes addWaypoint exact.
private _fnc_target = {
    params ["_x", "_y", "_zArr"];
    if (_zArr isEqualTo []) exitWith {[_group, _x, _y] call FUNC(targetPosition)};
    [[_x, _y, _zArr select 0], -1]
};

if (GVAR(diagnostics)) then {
    [_group, _type] call FUNC(diagCommand);
};

switch (_type) do {
    case "move": {
        private _target = _extra call _fnc_target;
        [_group] call FUNC(clearOrders);
        [_group, [_target + ["MOVE"]]] call FUNC(addRoute);
        [_id, true] call _fnc_ack;
    };
    case "search_and_destroy": {
        private _target = _extra call _fnc_target;
        [_group] call FUNC(clearOrders);
        [_group, [_target + ["SAD"]]] call FUNC(addRoute);
        [_id, true] call _fnc_ack;
    };
    case "patrol": {
        _extra params ["_loop"];
        private _coords = _extra select [1];
        private _stops = [];
        for "_i" from 0 to (count _coords) - 1 step 3 do {
            private _target = (_coords select [_i, 3]) call _fnc_target;
            _stops pushBack (_target + ["MOVE"]);
        };
        [_group] call FUNC(clearOrders);
        [_group, _stops, _loop] call FUNC(addRoute);
        [_id, true] call _fnc_ack;
    };
    case "defend_zone": {
        private _target = _extra call _fnc_target;
        [_group] call FUNC(clearOrders);
        // HOLD moves the group there and never completes, so it stays until
        // its next command. GUARD would let it leave to meet enemies reported
        // elsewhere, and SENTRY completes at the first enemy it sees.
        [_group, [_target + ["HOLD"]]] call FUNC(addRoute);
        [_id, true] call _fnc_ack;
    };
    case "support": {
        _extra params ["_supportedId", "_supportType"];
        private _supported = _supportedId call BIS_fnc_groupFromNetId;
        // The server knows the group, but it can be deleted, or lose its last
        // member, before the next push says so.
        if !([_supported] call FUNC(hasLivingMember)) exitWith {
            [_id, false, "supported group is gone"] call _fnc_ack;
        };
        // The type changes nothing yet; logged so an operator can see what a
        // client asked for.
        diag_log format ["[minerva] support: %1 follows %2 (type: %3)", _groupId, _supportedId, _supportType];
        [_group, _supported] call FUNC(followGroup);
        [_id, true] call _fnc_ack;
    };
    case "stop": {
        [_group] call FUNC(clearOrders);
        // The leader can be dead for a moment, before the group has a new one.
        private _anchor = leader _group;
        if (!alive _anchor) then {
            _anchor = (units _group) select ((units _group) findIf {alive _x});
        };
        // Deleting a group's current waypoint does not stop it: it carries on
        // to where that waypoint was. A waypoint where the leader stands does.
        // It is a HOLD, which never completes, because a group left without a
        // waypoint has nothing to keep it from going after an enemy. It does
        // not touch the rules of engagement, and goes with the next command's
        // fnc_clearOrders; doStop would need a doFollow from every command.
        // The name lets fnc_pushGroup report the group as having no orders.
        (_group addWaypoint [getPosASL _anchor, -1, -1, STOP_WAYPOINT_NAME]) setWaypointType "HOLD";
        [_group] call FUNC(startRoute);
        [_id, true] call _fnc_ack;
    };
    default {
        [_id, false, format ["unknown command type: %1", _type]] call _fnc_ack;
    };
};
