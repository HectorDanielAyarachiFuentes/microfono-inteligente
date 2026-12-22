-- install.sh copies this to ~/.config/hypr/qw-bridge.lua and loads it from hyprland.lua. Or paste it into your config.

-- the bridge's hidden X11 window shouldn't take focus when it's created
hl.window_rule({ match = { initial_class = "^(qw-proxy)$" }, no_initial_focus = true })

-- qw-bridge turns this on while you dictate, otherwise quick write's popup steals keyboard focus
qw_popup_rule = hl.window_rule({
    name = "qw-popup",
    match = { class = "com.anthropic.Claude", float = true },
    no_initial_focus = true,
    no_focus = true,
})
qw_popup_rule:set_enabled(false)

-- pinned, or Hyprland leaves the popup invisible once you've switched workspaces with it open
qw_popup_look = hl.window_rule({
    name = "qw-popup-look",
    match = { class = "com.anthropic.Claude", float = true },
    pin = true,
    no_blur = true,
    no_shadow = true,
})

hl.on("hyprland.start", function()
    hl.exec_cmd([[qw-bridge 2>"$XDG_RUNTIME_DIR/qw-bridge.log"]])
end)
