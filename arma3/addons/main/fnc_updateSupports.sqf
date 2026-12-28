#include "script_component.hpp"
/*
    Run by CBA every SUPPORT_INTERVAL seconds: moves each supporting group
    after the group it supports, and ends the support once either has no
    living member left. The supporter then finishes the leg it is on, i.e. it
    goes to where the supported group last was.
*/
{
    (GVAR(supports) get _x) params ["_supporter", "_supported", "_supportedId", "_lastPos"];
    private _isGone = [_supporter, _supported] findIf {!([_x] call FUNC(hasLivingMember))} >= 0;
    if (_isGone) then {
        GVAR(supports) deleteAt _x;
        diag_log format ["[minerva] support: %1 stopped following %2: a group is gone", _x, _supportedId];
    } else {
        // Only after a real move: a new leg makes the supporter form up and
        // set off again, which small shifts of the leader are not worth.
        if ((leader _supported) distance2D _lastPos > SUPPORT_RETARGET) then {
            [_supporter, _supported] call FUNC(followGroup);
        };
    };
} forEach (keys GVAR(supports)); // a copy, since the loop changes the map
