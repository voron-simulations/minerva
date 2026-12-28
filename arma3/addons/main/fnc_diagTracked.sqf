#include "script_component.hpp"
/*
    Returns the groups that have an order to carry out (a waypoint ahead or a
    running support), the ones Minerva commanded last first.
*/
private _tracked = allGroups select {
    private _current = currentWaypoint _x;
    (side _x) in [west, east, independent, civilian]
        && {[_x] call FUNC(hasLivingMember)}
        && {
            (_x call BIS_fnc_netId) in GVAR(supports)
                // A stopped group keeps its waypoint for good, but is meant to
                // stand still.
                || {_current < count waypoints _x
                    && {(waypointName [_x, _current]) isNotEqualTo STOP_WAYPOINT_NAME}}
        }
};
private _recent = GVAR(diagRecent) select {_x in _tracked};
_recent + (_tracked - _recent)
