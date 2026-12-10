---@meta laztty

---@alias laztty.CursorStyle 'BlinkingBlock'|'SteadyBlock'|'BlinkingBar'|'SteadyBar'|'BlinkingUnderline'|'SteadyUnderline'
---@alias laztty.Direction 'Left'|'Right'|'Up'|'Down'|'left'|'right'|'up'|'down'

---@class (exact) laztty.Colors
---@field foreground? string # 既定の文字色 (#RRGGBB)
---@field background? string # 既定の背景色
---@field cursor_fg? string # カーソルに重なる文字
---@field cursor_bg? string # カーソル本体
---@field cursor_border? string # カーソルの輪郭
---@field compose_cursor? string # Leader 待機中と IME 変換中のカーソル色
---@field pane_focus_glow? string # Acrylic のアクティブペインの光彩色 (#RRGGBB、既定は #8edbb4)

---@class laztty.Action

---@class laztty.UnitAction: laztty.Action
---@overload fun(): laztty.Action

---@class (exact) laztty.PaneResize
---@field [1] laztty.Direction
---@field [2] integer

---@class (exact) laztty.KeyBinding
---@field key string
---@field mods? string # CTRL、SHIFT、ALT、SUPER、HYPER、META、LEADER を | で区切る
---@field action laztty.Action

---@class (exact) laztty.Config
---@field default_prog? string[] # 実行ファイルと引数
---@field clipboard_read? 'ask'|'allow'|'deny' # OSC 52 によるクリップボードの読み取り (既定は 'ask')
---@field font? string # フォントファミリー
---@field font_size? number # ポイント (0 < pt <= 256)
---@field win32_system_backdrop? "Acrylic"|"Disable" # Windows の背景素材
---@field window_background_opacity? number # 0 は透明、1 は不透明
---@field colors? laztty.Colors
---@field default_cursor_style? laztty.CursorStyle
---@field cursor_blink_rate? integer # 点滅の間隔 (ms)
---@field kitty_graphics? {allow_local_media?: boolean, image_storage_mib?: integer} # ローカル転送許可と画面ごとの保存上限 (MiB)
---@field keys? laztty.KeyBinding[]
---@field leader? {key: string, mods?: string, timeout_milliseconds?: integer}
---@field key_tables? table<string, laztty.KeyBinding[]>

---@class (exact) laztty.Actions
---@field show_launcher fun(): laztty.Action
---@field ShowLauncher laztty.UnitAction
---@field spawn_tab fun(): laztty.Action
---@field SpawnTab laztty.UnitAction
---@field spawn_command_in_new_tab fun(command: {args: string[], cwd?: string, label?: string}): laztty.Action
---@field SpawnCommandInNewTab fun(command: {args: string[], cwd?: string, label?: string}): laztty.Action
---@field spawn_ssh_in_new_tab fun(profile: {host: string}): laztty.Action
---@field SpawnSshInNewTab fun(profile: {host: string}): laztty.Action
---@field spawn_window fun(): laztty.Action
---@field SpawnWindow laztty.UnitAction
---@field spawn_command_in_new_window fun(command: {args: string[], cwd?: string, label?: string}): laztty.Action
---@field SpawnCommandInNewWindow fun(command: {args: string[], cwd?: string, label?: string}): laztty.Action
---@field spawn_ssh_in_new_window fun(profile: {host: string}): laztty.Action
---@field SpawnSshInNewWindow fun(profile: {host: string}): laztty.Action
---@field search fun(source: 'CurrentSelectionOrEmptyString'): laztty.Action
---@field Search fun(source: 'CurrentSelectionOrEmptyString'): laztty.Action
---@field clear_scrollback fun(target: 'ScrollbackOnly'): laztty.Action
---@field ClearScrollback fun(target: 'ScrollbackOnly'): laztty.Action
---@field activate_command_palette fun(): laztty.Action
---@field ActivateCommandPalette laztty.UnitAction
---@field activate_copy_mode fun(): laztty.Action
---@field ActivateCopyMode laztty.UnitAction
---@field copy_to fun(target: 'Clipboard'): laztty.Action
---@field CopyTo fun(target: 'Clipboard'): laztty.Action
---@field paste_from fun(target: 'Clipboard'): laztty.Action
---@field PasteFrom fun(target: 'Clipboard'): laztty.Action
---@field scroll_by_prompt fun(prompts: integer): laztty.Action
---@field ScrollByPrompt fun(prompts: integer): laztty.Action
---@field scroll_by_page fun(pages: integer): laztty.Action
---@field ScrollByPage fun(pages: integer): laztty.Action
---@field scroll_by_line fun(lines: integer): laztty.Action
---@field ScrollByLine fun(lines: integer): laztty.Action
---@field send_string fun(text: string): laztty.Action
---@field SendString fun(text: string): laztty.Action
---@field split_pane fun(options: {direction: laztty.Direction}): laztty.Action
---@field SplitPane fun(options: {direction: laztty.Direction}): laztty.Action
---@field activate_pane_direction fun(direction: laztty.Direction): laztty.Action
---@field ActivatePaneDirection fun(direction: laztty.Direction): laztty.Action
---@field adjust_pane_size (fun(direction: laztty.Direction, cells: integer): laztty.Action)|(fun(resize: laztty.PaneResize): laztty.Action)
---@field AdjustPaneSize (fun(direction: laztty.Direction, cells: integer): laztty.Action)|(fun(resize: laztty.PaneResize): laztty.Action)
---@field activate_tab_relative fun(offset: integer): laztty.Action
---@field ActivateTabRelative fun(offset: integer): laztty.Action
---@field activate_tab fun(index: integer): laztty.Action
---@field ActivateTab fun(index: integer): laztty.Action
---@field close_current_tab fun(options: {confirm: boolean}): laztty.Action
---@field CloseCurrentTab fun(options: {confirm: boolean}): laztty.Action
---@field activate_key_table fun(options: {name: string, one_shot?: boolean}): laztty.Action
---@field ActivateKeyTable fun(options: {name: string, one_shot?: boolean}): laztty.Action
---@field pop_key_table fun(): laztty.Action
---@field PopKeyTable laztty.UnitAction
---@field release_webview_focus fun(): laztty.Action
---@field ReleaseWebViewFocus laztty.UnitAction
---@field close_current_pane fun(options: {confirm: boolean}): laztty.Action
---@field CloseCurrentPane fun(options: {confirm: boolean}): laztty.Action
---@field reload_configuration fun(): laztty.Action
---@field ReloadConfiguration laztty.UnitAction
---@field disable_default_assignment fun(): laztty.Action
---@field DisableDefaultAssignment laztty.UnitAction
---@field minimize_window fun(): laztty.Action
---@field MinimizeWindow laztty.UnitAction
---@field toggle_maximize_window fun(): laztty.Action
---@field ToggleMaximizeWindow laztty.UnitAction
---@field copy_or_interrupt fun(): laztty.Action
---@field CopyOrInterrupt laztty.UnitAction
---@field increase_font_size fun(): laztty.Action
---@field IncreaseFontSize laztty.UnitAction
---@field decrease_font_size fun(): laztty.Action
---@field DecreaseFontSize laztty.UnitAction
---@field reset_font_size fun(): laztty.Action
---@field ResetFontSize laztty.UnitAction
---@field toggle_full_screen fun(): laztty.Action
---@field ToggleFullScreen laztty.UnitAction
---@field toggle_backdrop fun(): laztty.Action
---@field ToggleBackdrop laztty.UnitAction
---@field set_cursor_color fun(color?: string): laztty.Action
---@field SetCursorColor fun(color?: string): laztty.Action

---@class (exact) laztty.UserVarEvent
---@field pane_id integer # 送信元ペインの ID
---@field name string
---@field value string # Base64 デコード後の UTF-8

---@class (exact) laztty.CommandFinishedEvent
---@field pane_id integer # 送信元ペインの ID
---@field exit_code integer

---@class laztty.Module
---@field action laztty.Actions
---@field keymap {set: fun(lhs: string, action: laztty.Action, options?: {table: string})}
local laztty = {}

---@return laztty.Config
function laztty.config_builder() end

---@param family string
---@return string
function laztty.font(family) end

---@param name string
---@param handler laztty.Action|fun(event: laztty.UserVarEvent): laztty.Action?
function laztty.on_user_var_set(name, handler) end

---@param handler fun(event: laztty.CommandFinishedEvent): laztty.Action?
function laztty.on_command_finished(handler) end

return laztty
