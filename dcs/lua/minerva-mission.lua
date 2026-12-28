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

    local function living_groups()
        local groups = {}
        for _, side in pairs(coalition.side) do
            for _, group in pairs(coalition.getGroups(side)) do
                if is_alive(group) then
                    groups[#groups + 1] = group
                end
            end
        end
        return groups
    end

    local function read_airbases()
        local airbases = {}
        for _, airbase in pairs(world.getAirbases()) do
            airbases[#airbases + 1] = {
                name = airbase:getName(),
                category = airbase:getDesc().category,
                coalition = airbase:getCoalition(),
                position = airbase:getPoint(),
            }
        end
        return airbases
    end

    -- Start ---------------------------------------------------------------------

    local wind_point -- where the wind is sampled

    local function start()
        local airbases = read_airbases()
        local units = {}
        for _, group in pairs(living_groups()) do
            for _, unit in pairs(group:getUnits()) do
                units[#units + 1] = unit:getPoint()
            end
        end
        local date = env.mission.date
        local address = minerva.mission_start({
            theatre = env.mission.theatre,
            year = date.Year,
            month = date.Month,
            day = date.Day,
            abs_time = timer.getAbsTime(),
            listen_address = config.listen_address,
            airbases = airbases,
            units = units,
        })
        -- At ground level the engine always reports calm.
        local point = airbases[1] and airbases[1].position or units[1]
        local ground = land.getHeight({ x = point.x, y = point.z })
        wind_point = { x = point.x, y = ground + 10, z = point.z }
        env.info("[minerva] gRPC listening on " .. address)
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
                controller[step.method](controller, step.argument)
            end
            minerva.ack(order.ticket, true)
        end
    end

    local function carry_out_orders(now)
        for _, order in ipairs(minerva.poll(ORDERS_PER_TICK, now)) do
            local done, problem = pcall(carry_out, order)
            if not done then
                minerva.ack(order.ticket, false, tostring(problem))
                report_once(problem)
            end
        end
    end

    -- State ---------------------------------------------------------------------

    local groups, next_group, slice = {}, 1, 0
    local sweep_due, airbases_due = 0, 0

    local function begin_sweep(now)
        sweep_due = now + SWEEP
        minerva.sim({ abs_time = timer.getAbsTime(), wind = atmosphere.getWind(wind_point) })
        if now >= airbases_due then
            airbases_due = now + AIRBASE_REFRESH
            minerva.airbases(read_airbases())
        end
        groups, next_group = living_groups(), 1
        local names = {}
        for i, group in ipairs(groups) do
            names[i] = group:getName()
        end
        slice = minerva.roster(names)
    end

    local function read_slice()
        local began = clock()
        local batch = {}
        local last = math.min(next_group + slice - 1, #groups)
        for i = next_group, last do
            local read, state = pcall(read_group, groups[i])
            if read then
                batch[#batch + 1] = state
            else
                report_once(state)
            end
        end
        next_group = last + 1
        slice = minerva.groups(batch, clock() - began)
    end

    -- Clock ---------------------------------------------------------------------

    local started = false

    local function tick(_, now)
        if not started then
            local success, problem = pcall(start)
            if not success then
                report_once(problem)
                return now + START_RETRY
            end
            started = true
        end
        local success, problem = pcall(function()
            carry_out_orders(now)
            if next_group > #groups and now >= sweep_due then
                begin_sweep(now)
            end
            read_slice()
        end)
        if not success then
            report_once(problem)
        end
        return now + TICK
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
