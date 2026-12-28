#include "script_component.hpp"
/*
    Drops every order a group has: its waypoints and, if it is supporting
    another group, the follow that would otherwise give it new ones. Kept in
    one place so no command can replace the waypoints and forget the follow.

    The group itself keeps going to where its current waypoint was until it
    gets a new one, see fnc_executeCommand's "stop". The waypoint that a stop
    leaves is deleted like any other, which is all it takes to undo a stop.
*/
params ["_group"];

GVAR(supports) deleteAt (_group call BIS_fnc_netId);

// Index 0 is the group's implicit start waypoint, which fnc_pushGroup never
// reports. It is left in place: if it were deleted, the first waypoint a
// command adds would become index 0 and be hidden from every state push.
for "_i" from (count waypoints _group) - 1 to 1 step -1 do {
    deleteWaypoint [_group, _i];
};
