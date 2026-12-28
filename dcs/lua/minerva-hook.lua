-- Runs in DCS's hook environment, which exists for as long as DCS runs. Keeping
-- the module loaded here is half of its purpose: without it, DCS would unload the
-- module with every mission. The other half is to tell it when a mission ends.

local ok, failure = pcall(function()
    local folder = lfs.writedir() .. "Scripts/Minerva/"
    local cpath = package.cpath
    package.cpath = folder .. "?.dll;" .. cpath
    local loaded, minerva = pcall(require, "minerva_dcs")
    package.cpath = cpath
    assert(loaded, minerva)

    DCS.setUserCallbacks({
        onSimulationStop = function()
            local success, problem = pcall(minerva.hook, "simulation_stop")
            if not success then
                log.write("MINERVA", log.ERROR, tostring(problem))
            end
        end,
    })
end)

if not ok then
    log.write("MINERVA", log.ERROR, "hook not installed: " .. tostring(failure))
end
