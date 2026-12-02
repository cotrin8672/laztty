---@meta laztty

---@class LazttyAction
---@class LazttyKeyBinding
---@field key string
---@field mods? string
---@field action LazttyAction

---@class LazttyColors
---@field foreground? string # #RRGGBB
---@field background? string
---@field cursor_fg? string
---@field cursor_bg? string
---@field cursor_border? string
---@field compose_cursor? string
---@field selection_fg? string
---@field selection_bg? string
---@field ansi? string[] # Eight regular ANSI colors
---@field brights? string[] # Eight bright ANSI colors

---@class LazttyConfig
---@field default_prog? string[]
---@field launch_menu? LazttyLaunchCommand[]
---@field color_output? 'auto'|'always'|'never'
---@field font? string
---@field font_size? number
---@field synthetic_bold? boolean # Synthesize bold from the selected monochrome font
---@field start_maximized? boolean
---@field show_status_line? boolean
---@field initial_cols? integer
---@field initial_rows? integer
---@field default_cursor_style? 'BlinkingBlock'|'SteadyBlock'|'BlinkingBar'|'SteadyBar'|'BlinkingUnderline'|'SteadyUnderline'
---@field cursor_blink_rate? integer
---@field window_decorations? 'RESIZE'|'TITLE | RESIZE'|'FULL'
---@field window_background_opacity? number
---@field win32_system_backdrop? 'Acrylic'|'Disable'
---@field colors? LazttyColors
---@field keys? LazttyKeyBinding[]
---@field leader? {key:string, mods?:string, timeout_milliseconds?:integer}
---@field report_unmodified_auxiliary_buttons? boolean # Forward plain middle and right clicks to TUI mouse reporting

---@class LazttyLaunchCommand
---@field args string[]
---@field label? string
---@field cwd? string

---@class LazttyActions
---@field ShowLauncher LazttyAction
---@field SpawnWindow LazttyAction
---@field SpawnCommandInNewWindow fun(command:LazttyLaunchCommand):LazttyAction
---@field Search fun(source:'CurrentSelectionOrEmptyString'):LazttyAction
---@field CopyTo fun(target:'Clipboard'):LazttyAction
---@field PasteFrom fun(target:'Clipboard'):LazttyAction
---@field ScrollByPage fun(pages:integer):LazttyAction
---@field ScrollByLine fun(lines:integer):LazttyAction
---@field SendString fun(text:string):LazttyAction
---@field CloseCurrentPane fun(options:{confirm:boolean}):LazttyAction
---@field ReloadConfiguration LazttyAction
---@field DisableDefaultAssignment LazttyAction
---@field MinimizeWindow LazttyAction
---@field ToggleMaximizeWindow LazttyAction
---@field CopyOrInterrupt LazttyAction
---@field IncreaseFontSize LazttyAction
---@field DecreaseFontSize LazttyAction
---@field ResetFontSize LazttyAction
---@field ToggleFullScreen LazttyAction
---@field ToggleBackdrop LazttyAction
---@field ActivateCommandPalette LazttyAction
---@field ActivateCopyMode LazttyAction

---@class LazttyModule
---@field config_dir string
---@field action LazttyActions
local laztty = {}

---@return LazttyConfig
function laztty.config_builder() end

---@param family string
---@return string
function laztty.font(family) end

---@param event 'gui-startup'|'config-loaded'
---@param callback fun(config:LazttyConfig)
function laztty.on(event, callback) end

return laztty
