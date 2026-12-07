-- Reaper-owned Hyprland layer & window rules drop-in.
-- Any Hyprland 0.57 Lua setup (kuwai, Omarchy, or standalone) can `require` this file.
local M = {}

function M.apply(hypr)
    local layer = hypr.layerrule or hypr.layer_rule
    if type(layer) == "function" then
        layer({
            name = "reaper-private",
            ["match:namespace"] = "^reaper-(pill|toast|pin|pins-tray|scroll|freeze|drag)$",
            no_screen_share = true,
            no_anim = true,
        })
        layer({
            name = "reaper-overlay-clear",
            ["match:namespace"] = "^reaper-(hud|region|cursor|guide)$",
            no_anim = true,
            blur = false,
        })
    end
end

return M
