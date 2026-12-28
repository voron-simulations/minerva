#include "script_component.hpp"
/*
    Logs a group just before a command changes its orders, and again once the
    AI has had time to react to them.
*/
params ["_group", "_type"];

// Deleted groups are dropped here, so the list does not grow without end.
GVAR(diagRecent) = [_group] + (GVAR(diagRecent) select {!isNull _x && {_x isNotEqualTo _group}});

[_group, "before:" + _type, "command"] call FUNC(diagGroup);
[FUNC(diagGroup), [_group, "after:" + _type, "command"], DIAG_AFTER_COMMAND] call CBA_fnc_waitAndExecute;
