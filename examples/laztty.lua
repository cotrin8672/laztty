local laztty = require 'laztty'
local config = laztty.config_builder()

config.default_prog = { 'nu' }
config.color_output = 'always'
config.font = laztty.font 'UDEV Gothic 35NFLG'
config.font_size = 11
config.synthetic_bold = true
config.window_decorations = 'RESIZE'
config.win32_system_backdrop = 'Acrylic'
config.window_background_opacity = 0
config.start_maximized = true
config.show_status_line = true
config.initial_cols = 80
config.initial_rows = 25
config.default_cursor_style = 'BlinkingBlock'
config.cursor_blink_rate = 500
config.report_unmodified_auxiliary_buttons = false

config.colors = {
  foreground = '#ffffff', background = '#16181a',
  cursor_fg = '#16181a', cursor_bg = '#ffffff', cursor_border = '#ffffff',
  compose_cursor = '#ffbd5e',
  selection_fg = '#ffffff', selection_bg = '#3c4048',
  ansi = { '#16181a', '#ff6e5e', '#5eff6c', '#f1ff5e', '#5ea1ff', '#bd5eff', '#5ef1ff', '#ffffff' },
  brights = { '#3c4048', '#ff6e5e', '#5eff6c', '#f1ff5e', '#5ea1ff', '#bd5eff', '#5ef1ff', '#ffffff' },
}

config.leader = { key = 'q', mods = 'CTRL', timeout_milliseconds = 1000 }
config.keys = {
  { key = 't', mods = 'CTRL|SHIFT', action = laztty.action.ShowLauncher },
  { key = 'x', mods = 'LEADER', action = laztty.action.CloseCurrentPane { confirm = true } },
  { key = 'p', mods = 'CTRL|SHIFT', action = laztty.action.ActivateCommandPalette },
  { key = 'r', mods = 'CTRL|SHIFT', action = laztty.action.ReloadConfiguration },
  { key = 'F11', action = laztty.action.ToggleMaximizeWindow },
  { key = 'c', mods = 'CTRL', action = laztty.action.CopyOrInterrupt },
  { key = 'v', mods = 'CTRL', action = laztty.action.PasteFrom('Clipboard') },
  { key = 'Enter', mods = 'SHIFT', action = laztty.action.SendString('\n') },
  { key = '+', mods = 'CTRL', action = laztty.action.IncreaseFontSize },
  { key = '=', mods = 'CTRL', action = laztty.action.IncreaseFontSize },
  { key = 'Add', mods = 'CTRL', action = laztty.action.IncreaseFontSize },
  { key = '-', mods = 'CTRL', action = laztty.action.DecreaseFontSize },
  { key = 'Subtract', mods = 'CTRL', action = laztty.action.DecreaseFontSize },
  { key = '0', mods = 'CTRL', action = laztty.action.ResetFontSize },
  { key = 'Numpad0', mods = 'CTRL', action = laztty.action.ResetFontSize },
  { key = 'n', mods = 'CTRL|SHIFT', action = laztty.action.ToggleFullScreen },
  { key = 'b', mods = 'CTRL|SHIFT', action = laztty.action.ToggleBackdrop },
}

return config
