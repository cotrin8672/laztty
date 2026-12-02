local laztty = require 'laztty'
local config = laztty.config_builder()

config.default_prog = { 'nu' }
config.color_output = 'always'
config.font = laztty.font 'UDEV Gothic 35NFLG'
config.font_size = 11
config.window_decorations = 'RESIZE'
config.win32_system_backdrop = 'Acrylic'
config.window_background_opacity = 0

config.keys = {
  { key = 'r', mods = 'CTRL|SHIFT', action = laztty.action.ReloadConfiguration },
  { key = 'F11', action = laztty.action.ToggleMaximizeWindow },
}

return config
