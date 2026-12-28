#include "script_component.hpp"
/*
    Run by CBA every DIAG_INTERVAL seconds: closes the interval's line
    allowance, then logs every group that has an order.
*/
{
    // Said out loud, so that a missing line is not read as a missing unit.
    private _left = GVAR(diagLeft) get _x;
    if (_left < 0) then {
        diag_log format ["[minerva] diag: cap t=%1 kind=%2 omitted=%3", time toFixed 1, _x, -_left];
    };
    GVAR(diagLeft) set [_x, _y];
} forEach GVAR(diagBudget);

{
    [_x, "tick", "tick"] call FUNC(diagGroup);
} forEach (call FUNC(diagTracked));
