#include "script_component.hpp"
/*
    Called once a command that sends a group somewhere has placed its waypoints:
    starts the route and has fnc_updateRouteWatches watch for followers that stay
    behind. A new watch forgets what the previous route's knew of the vehicles.

    Not for Stop and Support. They call fnc_startRoute alone and leave the group
    unwatched, since fnc_clearOrders has ended any earlier watch.

    Params:
        _group   - GROUP
        _ordered - NUMBER, points in the command, for the diagnostics log
*/
params ["_group", "_ordered"];

[_group] call FUNC(startRoute);

private _groupId = _group call BIS_fnc_netId;
GVAR(routeWatches) set [_groupId, [_group, createHashMap]];

if (GVAR(diagnostics)) then {
    diag_log format [
        "[minerva] diag: route t=%1 g=%2 ordered=%3 placed=%4",
        time toFixed 1,
        _groupId,
        _ordered,
        // Without the implicit start waypoint, which is not the command's.
        (count waypoints _group) - 1
    ];
};
