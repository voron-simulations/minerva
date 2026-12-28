#include "\dw\minerva\addons\main\script_mod.hpp"

#define COMPONENT main
#define COMPONENT_BEAUTIFIED Main

// Seconds one push cycle spans: fnc_schedulePush gives every group a turn once per TICK.
#define TICK 1

// Longest a group goes without a group:upsert even when its payload is
// unchanged (fnc_pushGroup). The server's cache can diverge from what SQF
// remembers having sent (a reset, or a unit:remove for a unit the group still
// lists), and a periodic full push heals that without every such path having
// to invalidate the remembered payload. Longer values cut idle traffic
// further but leave a divergence visible for that much longer.
#define FULL_REFRESH 10

// Seconds between "push stats" log lines (fnc_schedulePush).
#define STATS_INTERVAL 60

// Seconds between checks on orders that need looking after: running supports
// (fnc_updateSupports) and followers on a route (fnc_updateRouteWatches).
#define ORDERS_INTERVAL 5

// Support (fnc_followGroup). How far in meters the supported group must have
// moved from where its supporter was last sent to have it sent again, and how
// far short of the supported leader the supporter stops.
#define SUPPORT_RETARGET 25
#define SUPPORT_STANDOFF 15

// How far in meters a follower that stands still is sent (fnc_kickFollower).
// Orders over 42 to 56 m were seen to get vehicles going. More than the distance
// at which src/followers.rs takes it for under way. When to do it is up to
// that file.
#define KICK_DISTANCE 50

// Name of the waypoint a Stop leaves (fnc_executeCommand), by which
// fnc_pushGroup tells it from a HOLD that someone ordered. A property of the
// waypoint itself, so it cannot outlive it.
#define STOP_WAYPOINT_NAME QGVAR(stop)

// Where the group's name is in the group:upsert arguments (fnc_pushGroup), for
// fnc_call to keep it out of the log. Change the two together.
#define UPSERT_NAME_INDEX 2

// Targets without an altitude (fnc_targetPosition). Height in meters above what
// is below it from which an aircraft counts as flying rather than landed, and
// the lowest height above the surface a flying one is sent to: the engine's
// default flying altitude, so that one just taking off is not kept that low.
#define FLYING_MIN_HEIGHT 5
#define FLIGHT_MIN_ALTITUDE 100

// AI diagnostics log (fnc_diagStart), when it is on. Seconds between snapshots
// of the groups under orders, seconds from a command to the snapshot after it,
// and the most lines per DIAG_INTERVAL: unit lines, once for the regular
// snapshots and once more for those around commands, and kill lines. A kill line
// names at most DIAG_MAX_KILL_GROUPS groups.
#define DIAG_INTERVAL 10
#define DIAG_AFTER_COMMAND 2
#define DIAG_MAX_UNIT_LINES 60
#define DIAG_MAX_KILL_LINES 20
#define DIAG_MAX_KILL_GROUPS 20

// Resolution of the group:upsert payload (fnc_pushGroup), as steps per unit:
// rounding multiplies and divides by an exact integer, where a step such as
// 0.1 is not exactly representable as a float. Engine floats jitter far below
// anything a consumer can use -- an idle unit shows a velocity z of ~2e-6 and
// sub-millimetre position drift -- and that jitter would make every payload
// differ from the last, defeating the unchanged check. The quantized value is
// both compared and sent, so the server never sees precision the comparison
// ignored.
//
// Positions are 0.1 m, not finer, because that is all that survives anyway:
// SQF numbers are 32-bit floats, with 1-2 mm resolution at 8-32 km map
// coordinates, and callExtension's number-to-text keeps ~6 significant digits,
// so 0.01 m never reached the extension for coordinates of 10 km or more.
// A finer grid would also flicker whenever boundary jitter crossed a cell edge.
// 0.1 m
#define QUANT_POS_PER_M 10
// 0.1 degree
#define QUANT_DIR_PER_DEG 10
// 0.01 m/s
#define QUANT_VELOCITY_PER_MS 100
// 0.001 of fuel, health and damage
#define QUANT_STATE_PER_UNIT 1000
