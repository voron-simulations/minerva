#include "script_component.hpp"
/*
    Run every ORDERS_INTERVAL seconds: looks after the followers of every group
    that a Move, SearchAndDestroy, Patrol or DefendZone sent somewhere. No such
    group, no work.

    An experiment. In groups of vehicles, followers were seen to stop far behind
    the leader and stay there. How well this gets them going so far:
    docs/in-game-testing.md.
*/

// Mission time, because it stands still with the vehicles while the game is
// paused, and runs with them under time acceleration. As a difference, because
// a number that grows for days would reach the extension without its seconds.
private _elapsed = time - GVAR(routeWatchesTime);
GVAR(routeWatchesTime) = time;

{
    (GVAR(routeWatches) get _x) params ["_group", "_memories"];
    if ([_group] call FUNC(hasLivingMember)) then {
        [_x, _group, _memories, _elapsed] call FUNC(stepRouteWatch);
    } else {
        GVAR(routeWatches) deleteAt _x;
    };
} forEach (keys GVAR(routeWatches)); // a copy, since the loop changes the map
