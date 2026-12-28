std = "lua51"
max_line_length = 110

-- What each DCS environment provides on top of Lua. Reading anything else, or
-- writing to a global, is an error.
files["lua/minerva-mission.lua"].read_globals = {
    "atmosphere", "coalition", "env", "Group", "land", "lfs", "timer", "world",
}
files["lua/minerva-hook.lua"].read_globals = { "DCS", "lfs", "log" }

files["tests/common/dcs_mock.lua"].globals = {
    "mock", "atmosphere", "coalition", "env", "Group", "land", "lfs", "os", "timer", "world",
}
files["tests/common/dcs_hook_mock.lua"].globals = {
    "callbacks", "DCS", "is_server", "lfs", "log", "logged",
}
