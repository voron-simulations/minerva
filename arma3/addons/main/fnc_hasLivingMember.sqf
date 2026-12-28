#include "script_component.hpp"
/*
    Whether a group has anyone left to carry out an order. False for grpNull
    too. A wiped-out group can go on existing, so isNull alone does not tell.
*/
params ["_group"];
(units _group) findIf {alive _x} >= 0
