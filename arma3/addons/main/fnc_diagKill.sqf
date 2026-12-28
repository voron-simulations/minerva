#include "script_component.hpp"
/*
    Logs a kill with the distance to the leader of every group that has an
    order, to see whether a kill is what sets a stuck group going again.
*/
params ["_killed"];
if !(["kill"] call FUNC(diagSpend)) exitWith {};

private _tracked = call FUNC(diagTracked);
private _distances = (_tracked select [0, DIAG_MAX_KILL_GROUPS]) apply {
    format ["%1@%2", _x call BIS_fnc_netId, (_killed distance2D (leader _x)) toFixed 0]
};
diag_log format [
    "[minerva] diag: kill t=%1 id=%2 type=%3 tracked=%4 leaders=%5",
    time toFixed 1,
    _killed call BIS_fnc_netId,
    typeOf _killed,
    count _tracked,
    [_distances joinString ",", "-"] select (_distances isEqualTo [])
];
