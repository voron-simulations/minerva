#include "script_component.hpp"
/*
    Logs one line for each living member of a group with what tells why it is
    not moving. Members, not vehicles: a crew's orders are its members'.

    Params:
        _group - GROUP, may have been deleted since the call was scheduled
        _why   - STRING, what prompted the snapshot, logged as is
        _kind  - STRING, the allowance the lines come out of (fnc_diagSpend)
*/
params ["_group", "_why", "_kind"];
if (isNull _group) exitWith {};

// Fields are split on spaces, and "STAG COLUMN" or "LEADER PLANNED" are one value.
private _fnc_word = {
    params ["_text"];
    if (_text isEqualTo "") exitWith {"-"};
    (_text splitString " ") joinString "_"
};
private _fnc_flag = {["0", "1"] select _this};
private _fnc_xy = {format ["%1,%2", (_this select 0) toFixed 0, (_this select 1) toFixed 0]};

private _groupId = _group call BIS_fnc_netId;
private _leader = leader _group;
private _groupFields = format [
    "wp=%1/%2 sup=%3 cmode=%4 smode=%5 form=%6",
    currentWaypoint _group,
    count waypoints _group,
    (_groupId in GVAR(supports)) call _fnc_flag,
    combatMode _group,
    speedMode _group,
    [formation _group] call _fnc_word
];

{
    if ([_kind] call FUNC(diagSpend)) then {
        private _unit = _x;
        private _vehicle = vehicle _unit;
        private _isMounted = _vehicle isNotEqualTo _unit;
        private _isLocal = local _unit;

        private _fnc_target = {
            params ["_target"];
            if (isNull _target) exitWith {"0"};
            format ["1@%1", (_unit distance2D _target) toFixed 0]
        };
        // These two only answer where the unit is local. Elsewhere they would
        // log an empty value that reads like an idle unit.
        private _destination = "remote";
        private _assigned = "remote";
        if (_isLocal) then {
            (expectedDestination _unit) params [["_position", [0, 0, 0]], ["_mode", ""]];
            _destination = format ["%1:%2", _position call _fnc_xy, [_mode] call _fnc_word];
            _assigned = [assignedTarget _unit] call _fnc_target;
        };

        diag_log format [
            "[minerva] diag: unit t=%1 why=%2 g=%3 u=%4 lead=%5 local=%6/%7 %8 beh=%9 cmd=%10 ready=%11 stopped=%12 dest=%13 pos=%14 v=%15 dlead=%16 veh=%17 drv=%18 cmdr=%19 canmove=%20 fuel=%21 life=%22 atgt=%23 etgt=%24",
            time toFixed 1,
            _why,
            _groupId,
            _unit call BIS_fnc_netId,
            (_unit isEqualTo _leader) call _fnc_flag,
            _isLocal call _fnc_flag,
            owner _unit,
            _groupFields,
            behaviour _unit,
            [currentCommand _unit] call _fnc_word,
            (unitReady _unit) call _fnc_flag,
            (stopped _unit) call _fnc_flag,
            _destination,
            (getPosASL _unit) call _fnc_xy,
            // m/s like the protocol, not km/h. Negative means reversing.
            ((speed _vehicle) / 3.6) toFixed 1,
            (_unit distance2D _leader) toFixed 0,
            if (_isMounted) then {format ["%1:%2", _vehicle call BIS_fnc_netId, typeOf _vehicle]} else {"-"},
            (_isMounted && {_unit isEqualTo (driver _vehicle)}) call _fnc_flag,
            // The crew member whose orders move the vehicle, often not the driver.
            (_isMounted && {_unit isEqualTo (effectiveCommander _vehicle)}) call _fnc_flag,
            (canMove _vehicle) call _fnc_flag,
            if (_isMounted) then {(fuel _vehicle) toFixed 2} else {"-"},
            lifeState _unit,
            _assigned,
            [getAttackTarget _unit] call _fnc_target
        ];
    };
} forEach ((units _group) select {alive _x});
