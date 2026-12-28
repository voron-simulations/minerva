#include "script_component.hpp"
/*
    Sets up the AI diagnostics log. Called at init, and only when the mode is
    on, so that nothing here runs or is registered otherwise.

    The log is for finding out why a group does not carry out an order on a
    server nobody can open a debug console on. It only reads state. Its lines
    are described in docs/adapter.md. They have netIds and class names in them,
    never the name of a group, unit or player.
*/

// Groups Minerva has commanded, latest first. They are logged ahead of the
// mission's own patrols, which could otherwise use up the lines.
GVAR(diagRecent) = [];

// Lines left in the current interval, per kind, so that a burst of one kind
// cannot push out the others. Negative once lines have been left out.
GVAR(diagLeft) = createHashMap;
GVAR(diagBudget) = createHashMapFromArray [
    ["tick", DIAG_MAX_UNIT_LINES],
    ["command", DIAG_MAX_UNIT_LINES],
    ["kill", DIAG_MAX_KILL_LINES]
];
{GVAR(diagLeft) set [_x, _y]} forEach GVAR(diagBudget);

addMissionEventHandler ["EntityKilled", {
    params ["_killed"];
    [_killed] call FUNC(diagKill);
}];
[FUNC(diagTick), DIAG_INTERVAL, []] call CBA_fnc_addPerFrameHandler;

diag_log format ["[minerva] diag: on, every %1 s", DIAG_INTERVAL];
