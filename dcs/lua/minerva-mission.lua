-- Runs in DCS's mission scripting environment. Reads the engine into plain tables
-- for the minerva_dcs module and applies the tasks it returns; it takes no
-- decisions of its own.
--
-- MissionScripting.lua has to load this file above the block that removes `os`,
-- `lfs` and `require`. An error here would keep that block from running, so
-- nothing may escape this file: hence the pcall around all of it.

local TICK = 0.1 -- seconds between ticks
local SWEEP = 1 -- least seconds between two sweeps over all groups
local AIRBASE_REFRESH = 10 -- seconds; airbases change hands, but rarely
local START_RETRY = 10 -- seconds until another attempt, e.g. if the port is taken
local ORDERS_PER_TICK = 8

local ok, failure = pcall(function()
    -- Gone once the sanitise block has run.
    local clock = os.clock
    local folder = lfs.writedir() .. "Scripts/Minerva/"

    local function load_module()
        local cpath = package.cpath
        package.cpath = folder .. "?.dll;" .. cpath
        local loaded, module = pcall(require, "minerva_dcs")
        package.cpath = cpath
        assert(loaded, module)
        return module
    end

    -- The file assigns plain variables and is kept away from everything else.
    local function load_config()
        local path = folder .. "minerva-config.lua"
        local config = {}
        if lfs.attributes(path) then
            setfenv(assert(loadfile(path)), config)()
        end
        return config
    end

    local minerva = load_module()
    -- Before anything else can fail: the hook takes silence for a script that is
    -- not installed.
    minerva.script_loaded()
    local config = load_config()

    -- A fault that persists would otherwise repeat ten times a second.
    local reported = {}
    local function report_once(problem)
        problem = tostring(problem)
        if not reported[problem] then
            reported[problem] = true
            env.error("[minerva] " .. problem)
        end
    end

    local function report_all(problems)
        for _, problem in ipairs(problems) do
            report_once(problem)
        end
    end

    -- Reading the engine --------------------------------------------------------

    local function read_unit(unit)
        local position = unit:getPosition()
        return {
            name = unit:getName(),
            type = unit:getTypeName(),
            position = position.p,
            forward = position.x,
            velocity = unit:getVelocity(),
            life = unit:getLife(),
            full_life = unit:getLife0(),
            fuel = unit:getFuel(),
            is_player = unit:getPlayerName() ~= nil,
            is_infantry = unit:hasAttribute("Infantry"),
            in_air = unit:inAir(),
        }
    end

    -- Units of a group that is activated later exist, but are not in play yet.
    local function in_play(unit)
        return unit:isExist() and unit:isActive()
    end

    local function read_group(group)
        local units = {}
        for _, unit in pairs(group:getUnits()) do
            if in_play(unit) then
                units[#units + 1] = read_unit(unit)
            end
        end
        return {
            name = group:getName(),
            coalition = group:getCoalition(),
            category = group:getCategory(),
            units = units,
        }
    end

    -- getGroups also returns dead groups.
    local function is_alive(group)
        return group:isExist() and group:getSize() > 0
    end

    local function read_airbase(airbase)
        return {
            name = airbase:getName(),
            category = airbase:getDesc().category,
            coalition = airbase:getCoalition(),
            position = airbase:getPoint(),
        }
    end

    -- Calls `read` on every object and leaves out those it fails for.
    local function read_all(objects, read)
        local results = {}
        for _, object in pairs(objects) do
            local success, result = pcall(read, object)
            if success then
                results[#results + 1] = result
            else
                report_once(result)
            end
        end
        return results
    end

    -- Start ---------------------------------------------------------------------

    local wind_point

    local function start()
        local units = {}
        for _, side in pairs(coalition.side) do
            read_all(coalition.getGroups(side), function(group)
                if is_alive(group) then
                    for _, unit in pairs(group:getUnits()) do
                        if unit:isExist() then
                            units[#units + 1] = unit:getPoint()
                        end
                    end
                end
            end)
        end
        local date = env.mission.date
        local started = minerva.mission_start({
            theatre = env.mission.theatre,
            year = date.Year,
            month = date.Month,
            day = date.Day,
            abs_time = timer.getAbsTime(),
            listen_address = config.listen_address,
            metrics_address = config.metrics_address,
            airbases = read_all(world.getAirbases(), read_airbase),
            units = units,
        })
        report_all(started.problems)
        wind_point = started.wind_point
        env.info("[minerva] gRPC listening on " .. started.address)
    end

    -- Orders --------------------------------------------------------------------

    local function carry_out(order)
        local group = Group.getByName(order.group)
        local state = group and is_alive(group) and read_group(group) or nil
        local heights = {}
        for i, point in ipairs(order.points) do
            heights[i] = land.getHeight(point)
        end
        local steps = minerva.plan(order.ticket, state, heights)
        if steps then
            local controller = group:getController()
            for _, step in ipairs(steps) do
                -- Not every method takes one, and a nil is an argument too.
                if step.argument then
                    controller[step.method](controller, step.argument)
                else
                    controller[step.method](controller)
                end
            end
            minerva.ack(order.ticket, true)
        end
    end

    local function carry_out_all(orders)
        for _, order in ipairs(orders) do
            local done, problem = pcall(carry_out, order)
            if not done then
                minerva.ack(order.ticket, false, tostring(problem))
                report_once(problem)
            end
        end
    end

    -- State ---------------------------------------------------------------------

    -- A sweep first lists what there is, one call to the engine per tick, and then
    -- reads it bit by bit. Airbases come first in `items`, groups after them.
    local phase = "idle" -- or "list" or "read"
    local sweep_due, airbases_due = 0, 0
    local sources, items, airbase_count, next_item = {}, {}, 0, 1
    local airbases = {}

    local function append(objects)
        for _, object in pairs(objects) do
            items[#items + 1] = object
        end
    end

    local function report_weather()
        local ground = land.getHeight(wind_point)
        -- At ground level the engine always reports calm.
        local point = { x = wind_point.x, y = ground + 10, z = wind_point.y }
        minerva.sim({ abs_time = timer.getAbsTime(), wind = atmosphere.getWind(point) })
    end

    local function begin_sweep(now)
        sweep_due = now + SWEEP
        items, airbase_count, next_item, airbases = {}, 0, 1, {}
        sources = {}
        if now >= airbases_due then
            airbases_due = now + AIRBASE_REFRESH
            sources[1] = function()
                append(world.getAirbases())
                airbase_count = #items
            end
        end
        for _, side in pairs(coalition.side) do
            sources[#sources + 1] = function() append(coalition.getGroups(side)) end
        end
        phase = "list"
        local success, problem = pcall(report_weather)
        if not success then
            report_once(problem)
        end
    end

    local function list_next()
        table.remove(sources, 1)()
        if #sources == 0 then
            minerva.begin_sweep(#items)
            phase = "read"
        end
    end

    -- A group that is there but cannot be read has to be told apart from one that
    -- is gone.
    local function unreadable(group, problem)
        local success, name = pcall(group.getName, group)
        return { name = success and name or nil, problem = tostring(problem) }
    end

    local function read_slice(slice)
        local began = clock()
        local first, last = next_item, math.min(next_item + slice - 1, #items)
        local batch = {}
        for i = first, last do
            local item = items[i]
            if i <= airbase_count then
                airbases[#airbases + 1] = read_all({ item }, read_airbase)[1]
            else
                local success, result = pcall(function()
                    return is_alive(item) and read_group(item) or nil
                end)
                if not success then
                    result = unreadable(item, result)
                end
                -- Nothing for a dead group, which is how the module notices.
                batch[#batch + 1] = result
            end
        end
        next_item = last + 1
        report_all(minerva.groups(batch, last - first + 1, clock() - began))
        if next_item > #items then
            phase = "idle"
            minerva.end_sweep()
            if airbase_count > 0 then
                report_all(minerva.airbases(airbases))
            end
        end
    end

    -- Clock ---------------------------------------------------------------------

    local yielded = false

    local function run_tick()
        local now = timer.getTime()
        local orders, slice = minerva.poll(ORDERS_PER_TICK, now, clock())
        carry_out_all(orders)
        -- Orders are work enough for one tick, but must not keep the state from
        -- ever being read.
        yielded = #orders > 0 and not yielded
        if yielded then
            return
        elseif phase == "list" then
            list_next()
        elseif phase == "read" then
            read_slice(slice)
        elseif now >= sweep_due then
            begin_sweep(now)
        else
            minerva.groups({}, 0, 0) -- removes what vanished
        end
    end

    local started = false

    local function tick()
        if not started then
            local success, problem = pcall(start)
            if not success then
                report_once(problem)
                return timer.getTime() + START_RETRY
            end
            started = true
        end
        local success, problem = pcall(run_tick)
        if not success then
            report_once(problem)
            phase = "idle"
        end
        -- Counted from now rather than from when this tick was due, or DCS would
        -- run all those it missed at once after a stall.
        return timer.getTime() + TICK
    end

    local events = {}
    function events.onEvent(_, event)
        if event.id ~= world.event.S_EVENT_BIRTH or not started then
            return
        end
        local success, problem = pcall(function()
            local spawned = event.initiator
            -- Statics are born as well and belong to no group.
            local group = spawned and spawned.getGroup and spawned:getGroup()
            if group then
                minerva.born(group:getName())
            end
        end)
        if not success then
            report_once(problem)
        end
    end

    world.addEventHandler(events)
    -- Not at once: the mission may not be populated while this file loads.
    timer.scheduleFunction(tick, nil, timer.getTime() + 1)
end)

if not ok and env then
    env.error("[minerva] not started: " .. tostring(failure))
end
