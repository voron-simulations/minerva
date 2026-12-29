#include "script_component.hpp"
/*
    Orders a vehicle that stands still behind its leader to a point a short way
    off. An order to a new place nearby was seen to wake such vehicles, repeating
    the one they had was not.

    doMove rather than commandMove, which does the same but also speaks on the
    radio (https://community.bistudio.com/wiki/commandMove).

    Params:
        _vehicle       - OBJECT
        _commander     - OBJECT, the unit to order
        _leaderVehicle - OBJECT
        _ways          - ARRAY of [name, degrees to add to the bearing of the
                         leader, meters], from the extension: it takes the first
                         that the terrain allows

    Returns the name of the way it was sent, "leader" if that is to where the
    leader is because no other would do, or "" if there was no place to send it.
*/
params ["_vehicle", "_commander", "_leaderVehicle", "_ways"];

private _isNaval = _vehicle isKindOf "Ship";
private _bearing = _vehicle getDir _leaderVehicle;
private _points = _ways apply {
    _x params ["_name", "_offset", "_distance"];
    [_name, _vehicle getPos [_distance, _bearing + _offset]]
};
_points pushBack ["leader", getPosATL _leaderVehicle];
private _usable = _points findIf {(surfaceIsWater (_x select 1)) isEqualTo _isNaval};
if (_usable < 0) exitWith {""};

(_points select _usable) params ["_name", "_point"];
_point params ["_posX", "_posY"];
// Height 0, because the leader can be on a bridge or in the air.
_commander doMove [_posX, _posY, 0];
_name
