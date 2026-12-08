---@meta laztty

---@alias laztty.CursorStyle 'BlinkingBlock'|'SteadyBlock'|'BlinkingBar'|'SteadyBar'|'BlinkingUnderline'|'SteadyUnderline'
---@alias laztty.Direction 'Left'|'Right'|'Up'|'Down'

---@class (exact) laztty.Colors
---@field foreground? string # 既定の文字色 (#RRGGBB)
---@field background? string # 既定の背景色
---@field cursor_fg? string # カーソルに重なる文字
---@field cursor_bg? string # カーソル本体
---@field cursor_border? string # カーソルの輪郭

---@class laztty.Action

---@class (exact) laztty.KeyBinding
---@field key string
---@field mods? string # CTRL、SHIFT、ALT を | で区切る
---@field action laztty.Action

---@class (exact) laztty.Config
---@field default_prog? string[] # 実行ファイルと引数
---@field font? string # フォントファミリー
---@field font_size? number # ポイント (0 < pt <= 256)
---@field window_background_opacity? number # 0 は透明、1 は不透明
---@field colors? laztty.Colors
---@field default_cursor_style? laztty.CursorStyle
---@field cursor_blink_rate? integer # 点滅の間隔 (ms)
---@field keys? laztty.KeyBinding[]

---@class (exact) laztty.Actions
---@field SpawnTab laztty.Action
---@field ReloadConfiguration laztty.Action
---@field SplitPane fun(options: { direction: laztty.Direction }): laztty.Action

---@class laztty.Module
---@field action laztty.Actions
local laztty = {}

---@return laztty.Config
function laztty.config_builder() end

---@param family string
---@return string
function laztty.font(family) end

return laztty
