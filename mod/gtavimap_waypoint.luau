--!strict
-- GTAVIMap waypoint bridge for VISE v0.4.x (GTA VI 1.0.2.1).
-- GTAVIMap rewrites this file when you double-click its map (or press Delete
-- to clear), with the requested coordinates baked in below. VISE hot-reloads
-- it, and the fresh copy acts once on its first tick. The shipped copy is
-- disabled.
--
-- Install: copy this file to <runner>/scripts/ (VODKA: vodka\scripts\,
-- LarpCity: bin\scripts\), next to gtavimap_sync.luau.
local ENABLED = false
local REQ_ID = ""
local CLEAR_WAYPOINT = false
local WAYPOINT_X = 0.0
local WAYPOINT_Y = 0.0

local function valid_handle(h: any): boolean
    if vise.native ~= nil and type(vise.native.handle_valid) == "function" then
        return type(h) == "string" and vise.native.handle_valid(h) == true
    end
    return type(h) == "string" and h ~= "0" and string.find(h, "[^%z%s]") ~= nil
end

if ENABLED then
    local done = (REQ_ID ~= "" and vise.storage.get("last_req_id") == REQ_ID)
    local logged_fail = false
    local attempts = 0
    vise.on_tick(function()
        if done or attempts >= 30 or not vise.native.available() then
            return
        end
        local ok_ped, ped = pcall(vise.native.call, "PLAYER::PLAYER_PED_ID", "->h")
        if not ok_ped or not valid_handle(ped) then
            return
        end
        attempts += 1
        if CLEAR_WAYPOINT then
            local ok = pcall(vise.native.call, "MAP::_CLEAR_ACTIVE_WAYPOINTS", "->")
            if ok then
                done = true
                if REQ_ID ~= "" then
                    vise.storage.set("last_req_id", REQ_ID)
                end
                vise.log("gtavimap_waypoint: cleared ok=true")
            elseif not logged_fail then
                logged_fail = true
                vise.log("gtavimap_waypoint: clear failed, retrying")
            end
            return
        end
        local ok_pos, _, _, pz = pcall(vise.native.call, "ENTITY::GET_ENTITY_COORDS", "h,b->v3", ped, true)
        local z = if ok_pos and type(pz) == "number" and pz == pz and math.abs(pz) ~= math.huge then pz else 0.0
        local ok = pcall(
            vise.native.call,
            "HUD::_SET_NEW_WAYPOINT_AT_COORD",
            "f32,f32,f32,i32->",
            WAYPOINT_X,
            WAYPOINT_Y,
            z,
            0
        )
        if ok then
            done = true
            if REQ_ID ~= "" then
                vise.storage.set("last_req_id", REQ_ID)
            end
            vise.log("gtavimap_waypoint: set (" .. tostring(WAYPOINT_X) .. ", " .. tostring(WAYPOINT_Y) .. ") ok=true")
        elseif not logged_fail then
            logged_fail = true
            vise.log("gtavimap_waypoint: set failed, retrying")
        end
    end)
end
