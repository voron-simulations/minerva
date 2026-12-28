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

// Terrain is the sea bed over water, where the surface is at 0.
private _fnc_surface = {0 max (getTerrainHeightASL _this)};
private _surface = [_x, _y] call _fnc_surface;
// Radius -1 puts the waypoint exactly here and takes ASL. Radius 0 looks for a
// free spot nearby instead, and was seen to land 9 m off.
if (!_isFlying) exitWith {[[_x, _y, _surface], -1]};

private _posASL = getPosASL _vehicle;
private _height = FLIGHT_MIN_ALTITUDE max ((_posASL select 2) - (_posASL call _fnc_surface));
[[_x, _y, _surface + _height], -1]
