#include "script_component.hpp"
/*
    Called once a command has added its waypoints. The engine's current
    waypoint may still point at the start waypoint, or at an index the clear
    removed, so the group is pointed at the command's first waypoint (index 1)
    explicitly instead of relying on where the engine left it. Nothing to do
    when the command added no waypoint at all.
*/
params ["_group"];
if ((count waypoints _group) <= 1) exitWith {};

// Unlike adding and deleting waypoints, setCurrentWaypoint only works where
// the group is local, which for a player's group or one on a headless client
// is not this server.
if (local _group) then {
    _group setCurrentWaypoint [_group, 1];
} else {
    [_group, [_group, 1]] remoteExec ["setCurrentWaypoint", groupOwner _group];
};
