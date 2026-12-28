#include "script_component.hpp"
/*
    Where to send a group that was given only a point on the map. Returns
    [position, placementRadius] for addWaypoint.

    That is the surface, except for a group flying an aircraft, which gets its
    current height above the surface instead: a waypoint on the ground is an
    order to fly into it for any AI that takes the waypoint's altitude
    literally. The height is above the surface at the target rather than above
    sea level, so a target on higher ground is not inside a hill.
*/
params ["_group", "_x", "_y"];

private _vehicle = vehicle (leader _group);
// The owner check leaves out passengers, who are ordered to a place on the
// ground wherever they are now. Parachutes are Air (and Helicopter) too.
private _isFlying = _vehicle isKindOf "Air"
    && {!(_vehicle isKindOf "ParachuteBase")}
    && {(getPos _vehicle) select 2 > FLYING_MIN_HEIGHT}
    && {([_vehicle] call FUNC(vehicleOwner)) isEqualTo _group};

// Radius 0 makes addWaypoint read the position as height above the surface.
if (!_isFlying) exitWith {[[_x, _y, 0], 0]};

// Terrain is the sea bed over water, where the surface is at 0.
private _fnc_surface = {0 max (getTerrainHeightASL _this)};
private _posASL = getPosASL _vehicle;
private _height = FLIGHT_MIN_ALTITUDE max ((_posASL select 2) - (_posASL call _fnc_surface));
// Radius -1 is needed for the altitude to be kept, and takes ASL.
[[_x, _y, ([_x, _y] call _fnc_surface) + _height], -1]
