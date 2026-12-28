#include "script_component.hpp"
/*
    Orders a vehicle that stands still behind its leader to a point a short way
    towards the leader. An order to a new place nearby was seen to wake
    such vehicles, repeating the one they had was not.

    doMove rather than commandMove, which does the same but also speaks on the
    radio (https://community.bistudio.com/wiki/commandMove).

    Returns whether there was a place to send it to.
*/
params ["_vehicle", "_commander", "_leaderVehicle"];

private _isNaval = _vehicle isKindOf "Ship";
private _points = [
    _vehicle getPos [KICK_DISTANCE, _vehicle getDir _leaderVehicle],
    getPosATL _leaderVehicle
];
private _usable = _points findIf {(surfaceIsWater _x) isEqualTo _isNaval};
if (_usable < 0) exitWith {false};

(_points select _usable) params ["_posX", "_posY"];
// Height 0, because the leader can be on a bridge or in the air.
_commander doMove [_posX, _posY, 0];
true
