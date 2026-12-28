-- Runs in DCS's hook environment, which exists for as long as DCS runs. Tells the
-- module when a mission ends, and the user when the mission script did not run in it.

local ok, failure = pcall(function()
    local folder = lfs.writedir() .. "Scripts/Minerva/"
    local cpath = package.cpath
    package.cpath = folder .. "?.dll;" .. cpath
    local loaded, minerva = pcall(require, "minerva_dcs")
    package.cpath = cpath
    assert(loaded, minerva)

    DCS.setUserCallbacks({
        onSimulationStop = function()
            local success, problem = pcall(function()
                local script_loaded = minerva.hook("simulation_stop")
                -- Multiplayer clients do not run mission scripts.
                if not script_loaded and DCS.isServer() then
                    log.write("MINERVA", log.ERROR, "the mission script did not run in this mission. "
                        .. "Unless a line with [minerva] above says why, MissionScripting.lua no longer "
                        .. "loads it, e.g. after a DCS update: run install.ps1 again")
                end
            end)
            if not success then
                log.write("MINERVA", log.ERROR, tostring(problem))
            end
        end,
    })
end)

if not ok then
    log.write("MINERVA", log.ERROR, "hook not installed: " .. tostring(failure))
end
