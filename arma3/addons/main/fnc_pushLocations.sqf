#include "script_component.hpp"
/*
    Publishes the map's named locations with one "sim:locations" call, each as
    [id, type, name, posASL]. Called once at init: the map config, which is
    all this reads, cannot change while a mission runs.

    The config is read directly instead of through nearestLocations because an
    entry's class name is an id that stays the same across missions and
    restarts, and because it leaves out locations a mission or mod creates.
*/
private _world = configFile >> "CfgWorlds" >> worldName;

private _fnc_toASL = {
    params ["_x", "_y"];
    // The sea surface where the ground lies below it (a bay, a pier).
    [_x, _y, 0 max getTerrainHeightASL [_x, _y]]
};

// Settlements, and NameLocal for the other named places an operator would
// point at (bases, quarries, and on most maps the airfields' names). Hills,
// vegetation and sea names are left out: there is nothing to hold there.
private _types = ["NameCityCapital", "NameCity", "NameVillage", "NameLocal", "Airport"];
private _named = "true" configClasses (_world >> "Names") select {
    getText (_x >> "type") in _types
        && {getText (_x >> "name") isNotEqualTo ""}
        && {count getArray (_x >> "position") >= 2}
} apply {
    [
        configName _x,
        getText (_x >> "type"),
        getText (_x >> "name"),
        getArray (_x >> "position") call _fnc_toASL
    ]
};

// Most maps have no "Airport" entries above, but every usable runway is in the
// config as an ILS position: the main one on the world itself, the rest under
// SecondaryAirports. The config gives them no name. The "airfield:" prefix
// cannot clash with a class name, which has no colon.
private _runways = [["airfield:main", _world]];
{
    _runways pushBack [format ["airfield:%1", configName _x], _x];
} forEach ("true" configClasses (_world >> "SecondaryAirports"));
private _airfields = _runways apply {
    _x params ["_id", "_config"];
    [_id, getArray (_config >> "ilsPosition")]
} select {
    // A world without a runway has no ILS position, or the [0, 0] default.
    (_x select 1) params [["_ilsX", 0], ["_ilsY", 0]];
    _ilsX > 0 && {_ilsY > 0}
} apply {
    _x params ["_id", "_pos"];
    [_id, "Airport", "Airfield", _pos call _fnc_toASL]
};

private _locations = _named + _airfields;
private _result = ["sim:locations", [_locations]] call FUNC(call);
if (!isNil "_result") then {
    diag_log format ["[minerva] locations: %1 published, %2 of them airfields", count _locations, count _airfields];
};
