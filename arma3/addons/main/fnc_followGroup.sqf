#include "script_component.hpp"
/*
    Sends a group to the group it supports and remembers the pair, so that
    fnc_updateSupports sends it again once the supported group has moved on.

    Each leg is an ordinary MOVE. A waypoint attached to the supported leader
    (waypointAttachVehicle) is only dependable for GETIN waypoints, and any
    waypoint is over once reached, so it would not keep following anyway.
*/
params ["_supporter", "_supported"];

private _target = leader _supported;
private _leader = leader _supporter;
// Stop short on the near side, so a supporting vehicle does not drive into
// the people it follows. Never farther out than the supporter already is.
private _standoff = SUPPORT_STANDOFF min (_target distance2D _leader);
(_target getPos [_standoff, _target getDir _leader]) params ["_x", "_y"];

[_supporter] call FUNC(clearOrders);
(_supporter addWaypoint ([_supporter, _x, _y] call FUNC(targetPosition))) setWaypointType "MOVE";
[_supporter] call FUNC(startRoute);

// After fnc_clearOrders, which forgets the pair. The supported group's id is
// kept because it is logged when that group is gone, too late to ask for it.
GVAR(supports) set [
    _supporter call BIS_fnc_netId,
    [_supporter, _supported, _supported call BIS_fnc_netId, getPosASL _target]
];
