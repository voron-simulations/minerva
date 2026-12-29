#include "script_component.hpp"
/*
    Run every ORDERS_INTERVAL seconds: tells the extension how the game is doing,
    for the metrics. One call for all of it, and only numbers that the engine has
    at hand or that take one pass over the units.
*/

// Headless clients count as players otherwise
// (https://community.bistudio.com/wiki/allPlayers).
private _players = allPlayers - (entities "HeadlessClient_F");

private _reported = ["sim:health", [
    [diag_fps, diag_fpsMin],
    time,
    [count _players, {!isPlayer _x} count allUnits, count GVAR(routeWatches)],
    [GVAR(turnsPushed), GVAR(turnsSkipped)]
]] call FUNC(call);

// Kept after a failure, so that the next report makes up for it.
if (!isNil "_reported") then {
    GVAR(turnsPushed) = 0;
    GVAR(turnsSkipped) = 0;
};
