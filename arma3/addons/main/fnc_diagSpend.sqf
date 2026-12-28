#include "script_component.hpp"
/*
    Takes one line of a kind ("tick", "command" or "kill") out of the current
    interval's allowance. Returns whether there was one left. Ask before
    building the line: the values cost more than the logging.
*/
params ["_kind"];
private _left = GVAR(diagLeft) get _kind;
GVAR(diagLeft) set [_kind, _left - 1];
_left > 0
