-- A stand-in for the environment DCS runs hook scripts in, which is a different
-- one from that of missions. Written from the public API documentation.

logged = {} -- one line of text per call to log.write
callbacks = nil -- what the script passed to DCS.setUserCallbacks
is_server = true -- false for a client of a multiplayer server

log = {
    ERROR = "error",
    write = function(source, level, text)
        logged[#logged + 1] = source .. " " .. level .. " " .. text
    end,
}
lfs = { writedir = function() return "/nowhere/" end }
DCS = {
    setUserCallbacks = function(given) callbacks = given end,
    isServer = function() return is_server end,
}
