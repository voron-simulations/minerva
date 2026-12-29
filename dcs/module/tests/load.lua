-- Loads the built module into a Lua that is not ours, as DCS does, and starts a
-- server from it. Takes the folder that holds libminerva_dcs.so.
-- Usage: lua5.1 dcs/module/tests/load.lua target/debug

package.cpath = assert(arg[1], "which folder?") .. "/lib?.so"
local minerva = require("minerva_dcs")

local origin = { x = 0, y = 0, z = 0 }
local started = minerva.mission_start({
    theatre = "Caucasus",
    year = 2020,
    month = 1,
    day = 1,
    abs_time = 0,
    listen_address = "127.0.0.1:0",
    metrics_address = "127.0.0.1:0",
    airbases = { { name = "Batumi", category = 0, coalition = 1, position = origin } },
    units = {},
})
assert(started.address:match("^127%.0%.0%.1:%d+$"), started.address)

local orders, slice = minerva.poll(8, 0, os.clock())
assert(#orders == 0 and slice >= 1)

-- An error in Rust has to arrive as a Lua error.
local ok, problem = pcall(minerva.hook, "nonsense")
assert(not ok and tostring(problem):match("unknown hook event"), problem)

minerva.hook("simulation_stop")
print("loaded, served on " .. started.address)

-- Ends the process without closing the Lua state, which would unload the module
-- while the server's threads are still running its code.
os.exit(0)
