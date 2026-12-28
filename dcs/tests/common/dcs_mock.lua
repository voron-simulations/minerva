-- A stand-in for the part of DCS the adapter's scripts use, written from the
-- public API documentation. It proves that the scripts and the module agree with
-- that documentation, not that DCS does.
--
-- Anything the scripts touch that is not defined here is recorded in
-- `mock.failures`, also when the error is caught by a pcall, and fails the test.

mock = {
    failures = {},
    log = {}, -- { level = "info"|"error", text = ... }
    time = 0,
    start_time = 28800, -- 08:00
    paused = false,
    clock = 0, -- real time in seconds, as os.clock shows it
    speed = 1, -- simulation seconds per real second; 0 stops the real clock
    read_cost = 0, -- real seconds that reading a group takes
    height_cost = 0, -- real seconds that land.getHeight actually sleeps
    sleep = nil, -- set by the harness
    ground = 50, -- terrain height everywhere
    folder = nil, -- set by the harness: what lfs.writedir() returns
    timer_runs = 0,
    calls = {}, -- every controller call: { group = ..., method = ..., argument = ... }
}

local groups, groups_by_name = {}, {}
local airbases = {}
local timers = {}
local handlers = {}

local function fail(message)
    mock.failures[#mock.failures + 1] = message
    error(message, 3)
end

-- `declared_nil` lists fields the real thing leaves out in this situation.
local function strict(name, fields, declared_nil)
    return setmetatable(fields, {
        __index = function(_, key)
            if not (declared_nil and declared_nil[key]) then
                fail("DCS mock has no " .. name .. "." .. tostring(key))
            end
        end,
    })
end

local function class(name, methods)
    for method, body in pairs(methods) do
        methods[method] = function(self, ...)
            if type(self) ~= "table" or getmetatable(self) ~= methods then
                fail(name .. ":" .. method .. " called without an object")
            end
            return body(self, ...)
        end
    end
    methods.__index = function(_, key)
        return rawget(methods, key) or fail("DCS mock has no " .. name .. ":" .. tostring(key))
    end
    return methods
end

local function vec3(x, y, z)
    return strict("Vec3", { x = x, y = y, z = z })
end

-- Units ----------------------------------------------------------------------

-- Methods of a unit that is gone raise an error, as those of a deleted C++
-- object would.
local function alive(unit)
    if unit.dead then
        fail("dead unit used: " .. unit.name)
    end
    return unit
end

local Unit = class("Unit", {
    isExist = function(self) return not self.dead end,
    isActive = function(self) return alive(self).active end,
    getName = function(self) return alive(self).name end,
    getTypeName = function(self) return alive(self).type end,
    getPoint = function(self)
        local p = alive(self).position
        return vec3(p.x, p.y, p.z)
    end,
    getPosition = function(self)
        local p, heading = alive(self).position, self.heading
        return strict("Position3", {
            p = vec3(p.x, p.y, p.z),
            x = vec3(math.cos(heading), 0, math.sin(heading)),
        })
    end,
    getVelocity = function(self)
        local v = alive(self).velocity
        return vec3(v.x, v.y, v.z)
    end,
    getLife = function(self) return alive(self).life end,
    getLife0 = function(self) return alive(self).life0 end,
    getFuel = function(self) return alive(self).fuel end,
    getPlayerName = function(self) return alive(self).player or nil end,
    hasAttribute = function(self, attribute)
        return alive(self).attributes[attribute] == true
    end,
    inAir = function(self) return alive(self).in_air end,
    getGroup = function(self) return alive(self).group end,
})

-- Controllers ----------------------------------------------------------------

local AIRPLANE, HELICOPTER, GROUND = 0, 1, 2

local function check(condition, message)
    if not condition then
        fail("malformed task: " .. message)
    end
end

local function is_number(value)
    return type(value) == "number" and value == value
end

local function check_mission(group, params)
    local flies = group.category == AIRPLANE or group.category == HELICOPTER
    check(type(params.airborne) == "boolean", "airborne")
    check(params.airborne == group.units[1].in_air, "airborne does not match the group")
    check(#params.route.points > 0, "no points")
    for _, point in ipairs(params.route.points) do
        check(point.type == "Turning Point", "type")
        check(point.action == (group.category == GROUND and "Off Road" or "Turning Point"), "action")
        check(is_number(point.x) and is_number(point.y) and is_number(point.speed), "x, y, speed")
        check(point.speed_locked == true and point.ETA_locked == false, "locks")
        check(point.task.id == "ComboTask" and type(point.task.params.tasks) == "table", "task")
        if flies then
            check(is_number(point.alt) and point.alt_type == "BARO", "aircraft need an altitude")
        end
    end
end

local function check_orbit(group, params)
    check(group.category == AIRPLANE or group.category == HELICOPTER, "only aircraft orbit")
    check(params.pattern == "Circle", "pattern")
    check(is_number(params.point.x) and is_number(params.point.y), "point")
    check(is_number(params.speed) and is_number(params.altitude), "speed, altitude")
end

local tasks = {
    Mission = function(group, params)
        check_mission(group, params)
        group.route, group.next_point = params.route.points, 1
    end,
    Hold = function(group)
        check(group.category == GROUND, "only ground groups hold")
        group.route = false
    end,
    Orbit = function(group, params)
        check_orbit(group, params)
        group.route = false
    end,
}

local commands = {
    StopRoute = function(group, params)
        check(group.category == GROUND, "only ground groups stop their route")
        check(type(params.value) == "boolean", "value")
        group.stopped = params.value
    end,
}

local function controller_call(method, known)
    return function(self, argument)
        local group = self.group
        if mock.time - group.born < 2 then
            fail("DCS would crash: " .. group.name .. " given a task right after it spawned")
        end
        if group.broken then
            error("controller of " .. group.name .. " is broken")
        end
        mock.calls[#mock.calls + 1] = { group = group.name, method = method, argument = argument }
        local handler = known[argument.id]
        check(handler, "unknown " .. method .. " id " .. tostring(argument.id))
        handler(group, argument.params)
    end
end

local Controller = class("Controller", {
    resetTask = function(self, ...)
        check(select("#", ...) == 0, "resetTask takes no argument")
        mock.calls[#mock.calls + 1] = { group = self.group.name, method = "resetTask", argument = {} }
        self.group.route = false
    end,
    setTask = controller_call("setTask", tasks),
    setCommand = controller_call("setCommand", commands),
})

-- Groups ---------------------------------------------------------------------

local GroupMethods = class("Group", {
    isExist = function(self) return not self.dead end,
    getSize = function(self)
        local size = 0
        for _, unit in ipairs(self.units) do
            if not unit.dead then size = size + 1 end
        end
        return size
    end,
    getName = function(self) return self.name end,
    getCoalition = function(self) return self.coalition end,
    getCategory = function(self) return self.category end,
    getUnits = function(self)
        if self.dead then
            fail("dead group used: " .. self.name)
        end
        if self.unreadable then
            error("cannot read " .. self.name)
        end
        mock.clock = mock.clock + mock.read_cost
        -- Units that are dead stay in the list for a while.
        return { unpack(self.units) }
    end,
    getController = function(self)
        if self.dead then
            fail("controller of a dead group: " .. self.name)
        end
        return self.controller
    end,
})

local function raise(event)
    for _, handler in ipairs(handlers) do
        handler:onEvent(strict("event", event, { initiator = true }))
    end
end

local DEFAULTS = {
    [0] = { type = "F-15C", in_air = true, y = 5000 },
    [1] = { type = "UH-1H", in_air = true, y = 600 },
    [2] = { type = "T-72B", y = 50 },
    [3] = { type = "MOSCOW", y = 0 },
    [4] = { type = "Train", y = 50 },
}

-- spec: name, category, coalition, x (north), z (east), y (up), count, and any
-- field of a unit, which then applies to all of them. `units` overrides single ones.
function mock.add_group(spec)
    local group = setmetatable({
        name = spec.name,
        category = spec.category,
        coalition = spec.coalition or 2,
        born = mock.time,
        units = {},
        -- Declared here because the metatable refuses to read what is not set.
        dead = false,
        broken = false,
        unreadable = false,
        stopped = false,
        route = false,
        next_point = 1,
    }, GroupMethods)
    group.controller = setmetatable({ group = group }, Controller)
    local defaults = DEFAULTS[spec.category]
    for i = 1, spec.count or 1 do
        local own = spec.units and spec.units[i] or {}
        local function field(key, default)
            if own[key] ~= nil then return own[key] end
            if spec[key] ~= nil then return spec[key] end
            if defaults[key] ~= nil then return defaults[key] end
            return default
        end
        group.units[i] = setmetatable({
            name = own.name or (spec.name .. "-" .. i),
            group = group,
            type = field("type"),
            position = { x = field("x", 0), y = field("y"), z = field("z", 0) + (i - 1) * 10 },
            heading = field("heading", 0),
            velocity = field("velocity", { x = 0, y = 0, z = 0 }),
            life = field("life", 10),
            life0 = field("life0", 10),
            fuel = field("fuel", 1),
            player = field("player", false),
            attributes = field("attributes", {}),
            in_air = field("in_air", false),
            active = field("active", true),
            dead = false,
        }, Unit)
    end
    groups[#groups + 1] = group
    groups_by_name[spec.name] = group
    for _, unit in ipairs(group.units) do
        raise({ id = 15, initiator = unit })
    end
    return group
end

function mock.group(name)
    return groups_by_name[name]
end

function mock.kill(name)
    local group = groups_by_name[name]
    for _, unit in ipairs(group.units) do
        unit.dead = true
    end
    group.units, group.dead = {}, true
end

function mock.kill_unit(name, index)
    groups_by_name[name].units[index].dead = true
end

function mock.add_airbase(spec)
    spec.unreadable = spec.unreadable or false
    airbases[#airbases + 1] = spec
end

function mock.airbase(index)
    return airbases[index]
end

-- A static object being born: it has no getGroup.
function mock.add_static()
    raise({ id = 15, initiator = strict("StaticObject", {}, { getGroup = true }) })
    raise({ id = 15 })
    raise({ id = 1 })
end

-- Movement -------------------------------------------------------------------

local function move(group, dt)
    local target = group.route and not group.stopped and group.route[group.next_point]
    if not target then return end
    local lead
    for _, unit in ipairs(group.units) do
        if not unit.dead then
            lead = unit.position
            break
        end
    end
    if not lead then return end
    local north, east = target.x - lead.x, target.y - lead.z
    local distance = math.sqrt(north * north + east * east)
    local step = target.speed * dt
    if distance <= step then
        group.next_point = group.next_point + 1
        step = distance
    end
    if distance > 0 then
        for _, unit in ipairs(group.units) do
            unit.position.x = unit.position.x + north / distance * step
            unit.position.z = unit.position.z + east / distance * step
            unit.heading = math.atan2(east, north)
        end
    end
end

-- Runs the simulation for `dt` seconds, timers included.
function mock.advance(dt)
    if mock.paused then return end
    mock.time = mock.time + dt
    if mock.speed > 0 then
        mock.clock = mock.clock + dt / mock.speed
    end
    for _, group in ipairs(groups) do
        move(group, dt)
    end
    local due = timers
    timers = {}
    for _, entry in ipairs(due) do
        -- A callback that is overdue several times over runs as often, back to
        -- back. Tolerates the rounding errors of adding up ticks.
        while entry.time and entry.time <= mock.time + 1e-6 do
            mock.timer_runs = mock.timer_runs + 1
            entry.time = entry.callback(entry.argument, entry.time)
        end
        if entry.time then
            timers[#timers + 1] = entry
        end
    end
end

function mock.timer_count()
    return #timers
end

-- Globals --------------------------------------------------------------------

timer = strict("timer", {
    getTime = function() return mock.time end,
    getAbsTime = function() return mock.start_time + mock.time end,
    scheduleFunction = function(callback, argument, time)
        check(type(callback) == "function" and is_number(time), "scheduleFunction")
        timers[#timers + 1] = { callback = callback, argument = argument, time = time }
        return #timers
    end,
})

coalition = strict("coalition", {
    side = { NEUTRAL = 0, RED = 1, BLUE = 2 },
    -- Returns dead groups as well, as DCS does.
    getGroups = function(side)
        local found = {}
        for _, group in ipairs(groups) do
            if group.coalition == side then
                found[#found + 1] = group
            end
        end
        return found
    end,
})

Group = strict("Group", {
    getByName = function(name) return groups_by_name[name] end,
})

local Airbase = class("Airbase", {
    getName = function(self) return self.name end,
    getDesc = function(self)
        if self.unreadable then
            error("cannot read " .. self.name)
        end
        return strict("desc", { category = self.category })
    end,
    getCoalition = function(self) return self.coalition end,
    getPoint = function(self) return vec3(self.x, self.y, self.z) end,
})

world = strict("world", {
    event = strict("world.event", { S_EVENT_BIRTH = 15 }),
    addEventHandler = function(handler) handlers[#handlers + 1] = handler end,
    getAirbases = function()
        local found = {}
        for i, airbase in ipairs(airbases) do
            found[i] = setmetatable(airbase, Airbase)
        end
        return found
    end,
})

atmosphere = strict("atmosphere", {
    getWind = function(point)
        if point.y <= mock.ground then return vec3(0, 0, 0) end
        return vec3(3, 0, 4)
    end,
})

land = strict("land", {
    getHeight = function(point)
        check(is_number(point.x) and is_number(point.y), "getHeight takes a Vec2")
        if mock.height_cost > 0 then mock.sleep(mock.height_cost) end
        return mock.ground
    end,
})

local function logger(level)
    return function(text)
        mock.log[#mock.log + 1] = { level = level, text = text }
    end
end

env = strict("env", {
    info = logger("info"),
    error = logger("error"),
    mission = strict("env.mission", {
        theatre = "Caucasus",
        date = strict("date", { Year = 2026, Month = 1, Day = 1 }),
    }),
})

-- Real time only passes when a test says so, which keeps the adapter's pacing
-- the same on every machine.
os = strict("os", { clock = function() return mock.clock end })

-- Exists only until the sanitise block of MissionScripting.lua.
lfs = strict("lfs", {
    writedir = function() return mock.folder end,
    attributes = function(path)
        local file = io.open(path)
        if file then
            file:close()
            return {}
        end
    end,
})
