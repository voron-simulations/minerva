#include "script_component.hpp"
/*
    Drops every order a group has: its waypoints, the follow that would
    otherwise give it new ones if it is supporting another group, and the watch
    that would otherwise give its vehicles orders of their own. Kept in one place
    so no command can replace the waypoints and forget the others.

    The watch holds all there is to know about a kicked vehicle, so without it
    neither another kick nor the hand-back can follow. A vehicle kicked just
    before goes on to its point, KICK_DISTANCE away at most unless it was sent to
    the leader, and returns to formation from there by itself.

    The group itself keeps going to where its current waypoint was until it
    gets a new one, see fnc_executeCommand's "stop". The waypoint that a stop
    leaves is deleted like any other, which is all it takes to undo a stop.
*/
params ["_group"];

private _groupId = _group call BIS_fnc_netId;
GVAR(supports) deleteAt _groupId;
GVAR(routeWatches) deleteAt _groupId;

// Index 0 is the group's implicit start waypoint, which fnc_pushGroup never
// reports. It is left in place: if it were deleted, the first waypoint a
// command adds would become index 0 and be hidden from every state push.
for "_i" from (count waypoints _group) - 1 to 1 step -1 do {
    deleteWaypoint [_group, _i];
};
