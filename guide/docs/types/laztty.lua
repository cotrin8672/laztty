---@meta laztty

---@alias laztty.ColorOutput 'auto'|'always'|'never'
---@alias laztty.WindowDecorations 'RESIZE'|'TITLE | RESIZE'|'TITLE|RESIZE'|'FULL'
---@alias laztty.SystemBackdrop 'Acrylic'|'Disable'
---@alias laztty.ClipboardReadPolicy 'ask'|'allow'|'deny'
---@alias laztty.CursorStyle 'BlinkingBlock'|'SteadyBlock'|'BlinkingBar'|'SteadyBar'|'BlinkingUnderline'|'SteadyUnderline'
---@alias laztty.Direction 'Left'|'Right'|'Up'|'Down'|'left'|'right'|'up'|'down'

---@class (exact) laztty.Colors
---@field foreground? string # 既定の文字色 (#RRGGBB)
---@field background? string # 既定の背景色 (#RRGGBB)
---@field split? string # ペイン分割線の色 (#RRGGBB)
---@field pane_focus_glow? string # Acrylic のアクティブペインの光彩色 (#RRGGBB、既定は #8edbb4)
---@field ansi? string[] # ANSI 通常色 8 色 (#RRGGBB × 8)
---@field brights? string[] # ANSI 高輝度色 8 色 (#RRGGBB × 8)
---@field cursor_fg? string # ブロックカーソルに重なる文字の色 (#RRGGBB)
---@field cursor_bg? string # カーソル本体の色 (#RRGGBB)
---@field cursor_border? string # カーソル輪郭の色 (#RRGGBB)
---@field selection_fg? string # 選択範囲・検索強調の文字色 (#RRGGBB)
---@field selection_bg? string # 選択範囲・検索強調の背景色 (#RRGGBB)
---@field compose_cursor? string # Leader 待機中と IME 変換中のカーソル色 (#RRGGBB)

---@class (exact) laztty.LaunchCommand
---@field args string[] # 実行ファイルと引数（先頭は空白以外の文字列）
---@field cwd? string # 作業フォルダー
---@field label? string # ランチャーに表示する名前

---@class (exact) laztty.SshLaunch
---@field host string # ~/.ssh/config の Host 名（半角英数字・.・_・-、先頭は - 以外）

---@class (exact) laztty.StatusLineOptions
---@field background? string # サイドバーとホバータイトルバーの背景基準色 (#RRGGBB、既定は #181825)
---@field surface? string # ウィンドウボタンのホバー背景色 (#RRGGBB、既定は #313244)
---@field accent? string # ウィンドウボタンのアクセント色 (#RRGGBB、既定は #89b4fa)
---@field tab_max_width? integer # サイドバーの最大セル幅 (1〜65535、既定は 24)
---@field directory_max_width? integer # サイドバー内の作業フォルダー表示の最大セル幅 (1〜65535、既定は 10)

---@class (exact) laztty.ProgramResume
---@field mode 'off'|'ask'|'allowlist' # 既定は 'off'。自動再開には正常な終了と規則への一致が必要
---@field rules? laztty.ResumeRule[] # 'allowlist' のときだけ必須

---@class (exact) laztty.ResumeRule
---@field executable string # 実行ファイルの絶対パス
---@field cwd_under string # 作業フォルダーの基点の絶対パス
---@field args (string|{type:'uuid'})[] # 実行ファイルを除いた引数の並び

---@class (exact) laztty.KittyGraphicsOptions
---@field allow_local_media? boolean # ローカルファイル・共有メモリ転送の許可 (既定は false、SSH ペインでは無効)
---@field image_storage_mib? integer # 通常・代替画面ごとの画像保存上限 (1〜256 MiB、既定は 64)

---@class (exact) laztty.WebViewConfig
---@field html string # ローカルの .html / .htm パス（相対パスは設定ファイルのフォルダー基準）
---@field column? integer # 配置開始列 (0 始まり、既定は 0)
---@field row? integer # 配置開始行 (0 始まり、既定は 0)
---@field columns integer # 表示幅のセル数 (1〜65535)
---@field rows integer # 表示高さのセル数 (1〜65535)

---@class laztty.Action

---@class laztty.UnitAction: laztty.Action
---@overload fun(): laztty.Action

---@class (exact) laztty.PaneResize
---@field [1] laztty.Direction
---@field [2] integer # 変更するセル数 (1〜65535)

---@class (exact) laztty.Leader
---@field key string # 前置キー名
---@field mods? string # CTRL、SHIFT、ALT、SUPER を | で区切る（LEADER は不可。HYPER・META は受理されるが現行 GUI 入力で発火しない）
---@field timeout_milliseconds? integer # 待機時間 (ms、既定は 1000)

---@class (exact) laztty.KeyBinding
---@field key string # キー名（英数字、F1〜F24、Enter・Space・矢印・+・=・- 等）
---@field mods? string # CTRL、SHIFT、ALT、SUPER、LEADER を | で区切る（key_tables 内は LEADER 不可。HYPER・META は受理されるが現行 GUI 入力で発火しない）
---@field action laztty.Action|fun(event: laztty.KeyEvent): laztty.Action? # 関数は nil を返すとキーをペインへ送る

---@class (exact) laztty.Config
---@field default_prog? string[] # 実行ファイルと引数（ファイル内省略時は %COMSPEC% / cmd.exe）
---@field program_resume? laztty.ProgramResume # 作成時・復旧時に適用。'off' で復旧すると保存済みの再開候補は失効
---@field launch_menu? laztty.LaunchCommand[] # ShowLauncher の起動候補（通常 GUI のみ）
---@field color_output? laztty.ColorOutput # 端末出力の色方針（ファイル内省略時は 'auto'）
---@field font? string # フォントファミリー（ファイル内省略時は端末の既定フォント）
---@field font_size? number # ポイント (0 < pt <= 256、ファイル内省略時は 12)
---@field font_zoom_factor? number # ズーム倍率 (1.01〜2、既定は 1.1)
---@field synthetic_bold? boolean # 合成太字（ファイル内省略時は false）
---@field window_decorations? laztty.WindowDecorations # ウィンドウ枠（ファイル内省略時は 'RESIZE' 相当）
---@field window_background_opacity? number # 既定背景の不透明度 (0〜1。Acrylic 省略時は 0.55、通常は 1)
---@field backdrop_toggle_opacity? number # ToggleBackdrop で透過へ切り替えたときの不透明度 (0〜1、既定は 0.7)
---@field win32_system_backdrop? laztty.SystemBackdrop # Windows の背景素材（'Acrylic' または 'Disable'）
---@field colors? laztty.Colors # 端末・カーソル・選択・分割線の配色
---@field clipboard_read? laztty.ClipboardReadPolicy # OSC 52 によるクリップボード読み取り方針（既定は 'ask'）
---@field keys? laztty.KeyBinding[] # 通常のキー割り当て（既定は空）
---@field key_tables? table<string, laztty.KeyBinding[]> # 名前付きキーテーブルの割り当て
---@field leader? laztty.Leader # Leader 前置キーと待機時間
---@field report_unmodified_auxiliary_buttons? boolean # マウス報告有効時に修飾なしの左以外ボタンを送るか（ファイル内省略時は true）
---@field start_maximized? boolean # 最大化して起動するか（ファイル内省略時は false）
---@field show_status_line? boolean # 互換用（下部ステータスバー廃止に伴い現在の描画では未使用）
---@field status_line? laztty.StatusLineOptions # サイドバーとホバータイトルバーの配色・最大幅
---@field webview? laztty.WebViewConfig # ローカル HTML の固定セル配置（通常 GUI のみ）
---@field initial_cols? integer # 初期列数 (2〜32767、ファイル内省略時は 100)
---@field initial_rows? integer # 初期行数 (1〜32767、ファイル内省略時は 30)
---@field default_cursor_style? laztty.CursorStyle # カーソルの初期形状（既定は 'BlinkingBlock'）
---@field cursor_blink_rate? integer # カーソル点滅の間隔 (1 以上の整数 ms、既定は 500)
---@field kitty_graphics? laztty.KittyGraphicsOptions # Kitty Graphics のローカル転送許可と保存上限

---@class (exact) laztty.Actions
---@field show_launcher fun(): laztty.Action # ランチャーを開く（名前付きセッションは未対応）
---@field ShowLauncher laztty.UnitAction # ランチャーを開く（名前付きセッションは未対応）
---@field spawn_tab fun(): laztty.Action # 既定シェルで新しいタブを開く
---@field SpawnTab laztty.UnitAction # 既定シェルで新しいタブを開く
---@field spawn_command_in_new_tab fun(command: laztty.LaunchCommand): laztty.Action # 指定コマンドで新しいタブを開く
---@field SpawnCommandInNewTab fun(command: laztty.LaunchCommand): laztty.Action # 指定コマンドで新しいタブを開く
---@field spawn_ssh_in_new_tab fun(profile: laztty.SshLaunch): laztty.Action # SSH プロファイルで新しいタブを開く
---@field SpawnSshInNewTab fun(profile: laztty.SshLaunch): laztty.Action # SSH プロファイルで新しいタブを開く
---@field spawn_window fun(): laztty.Action # 既定シェルで新しいウィンドウを開く（名前付きセッションは未対応）
---@field SpawnWindow laztty.UnitAction # 既定シェルで新しいウィンドウを開く（名前付きセッションは未対応）
---@field spawn_command_in_new_window fun(command: laztty.LaunchCommand): laztty.Action # 指定コマンドで新しいウィンドウを開く（名前付きセッションは未対応）
---@field SpawnCommandInNewWindow fun(command: laztty.LaunchCommand): laztty.Action # 指定コマンドで新しいウィンドウを開く（名前付きセッションは未対応）
---@field spawn_ssh_in_new_window fun(profile: laztty.SshLaunch): laztty.Action # SSH プロファイルで新しいウィンドウを開く（名前付きセッションは未対応）
---@field SpawnSshInNewWindow fun(profile: laztty.SshLaunch): laztty.Action # SSH プロファイルで新しいウィンドウを開く（名前付きセッションは未対応）
---@field search fun(source: 'CurrentSelectionOrEmptyString'): laztty.Action # 履歴検索を開く（名前付きセッションは未対応）
---@field Search fun(source: 'CurrentSelectionOrEmptyString'): laztty.Action # 履歴検索を開く（名前付きセッションは未対応）
---@field clear_scrollback fun(target: 'ScrollbackOnly'): laztty.Action # スクロール履歴を消去する（名前付きセッションは未対応）
---@field ClearScrollback fun(target: 'ScrollbackOnly'): laztty.Action # スクロール履歴を消去する（名前付きセッションは未対応）
---@field activate_command_palette fun(): laztty.Action # コマンドパレットを開く（名前付きセッションは未対応）
---@field ActivateCommandPalette laztty.UnitAction # コマンドパレットを開く（名前付きセッションは未対応）
---@field activate_copy_mode fun(): laztty.Action # コピーモードを開始する（名前付きセッションは未対応）
---@field ActivateCopyMode laztty.UnitAction # コピーモードを開始する（名前付きセッションは未対応）
---@field copy_to fun(target: 'Clipboard'): laztty.Action # 選択範囲をコピーする（名前付きセッションは未対応）
---@field CopyTo fun(target: 'Clipboard'): laztty.Action # 選択範囲をコピーする（名前付きセッションは未対応）
---@field paste_from fun(target: 'Clipboard'): laztty.Action # クリップボードから貼り付ける
---@field PasteFrom fun(target: 'Clipboard'): laztty.Action # クリップボードから貼り付ける
---@field scroll_by_prompt fun(prompts: integer): laztty.Action # プロンプト単位で移動 (-32768〜32767、負数で上)
---@field ScrollByPrompt fun(prompts: integer): laztty.Action # プロンプト単位で移動 (-32768〜32767、負数で上)
---@field scroll_by_page fun(pages: integer): laztty.Action # ページ単位で移動 (-32768〜32767、負数で上)
---@field ScrollByPage fun(pages: integer): laztty.Action # ページ単位で移動 (-32768〜32767、負数で上)
---@field scroll_by_line fun(lines: integer): laztty.Action # 行単位で移動 (-32768〜32767、負数で上)
---@field ScrollByLine fun(lines: integer): laztty.Action # 行単位で移動 (-32768〜32767、負数で上)
---@field send_string fun(text: string): laztty.Action # 文字列をペインへ送信する
---@field SendString fun(text: string): laztty.Action # 文字列をペインへ送信する
---@field split_pane fun(options: {direction: laztty.Direction}): laztty.Action # ペインを指定方向へ分割する
---@field SplitPane fun(options: {direction: laztty.Direction}): laztty.Action # ペインを指定方向へ分割する
---@field activate_pane_direction fun(direction: laztty.Direction): laztty.Action # 指定方向の隣接ペインへ移動する
---@field ActivatePaneDirection fun(direction: laztty.Direction): laztty.Action # 指定方向の隣接ペインへ移動する
---@field adjust_pane_size (fun(direction: laztty.Direction, cells: integer): laztty.Action)|(fun(resize: laztty.PaneResize): laztty.Action) # ペイン境界をセル単位で調整 (cells は 1〜65535)
---@field AdjustPaneSize (fun(direction: laztty.Direction, cells: integer): laztty.Action)|(fun(resize: laztty.PaneResize): laztty.Action) # ペイン境界をセル単位で調整 (cells は 1〜65535)
---@field adjust_sidebar_width fun(columns: integer): laztty.Action # このウィンドウのサイドバー幅を列単位で変える (0 以外の -32768〜32767、正で広げる)
---@field AdjustSidebarWidth fun(columns: integer): laztty.Action # このウィンドウのサイドバー幅を列単位で変える (0 以外の -32768〜32767、正で広げる)
---@field activate_tab_relative fun(offset: integer): laztty.Action # 相対位置でタブを切り替える
---@field ActivateTabRelative fun(offset: integer): laztty.Action # 相対位置でタブを切り替える
---@field activate_tab fun(index: integer): laztty.Action # 番号でタブを選択する（0 始まり、負数は末尾基準で先頭 0 に丸める）
---@field ActivateTab fun(index: integer): laztty.Action # 番号でタブを選択する（0 始まり、負数は末尾基準で先頭 0 に丸める）
---@field close_current_tab fun(options: {confirm: boolean}): laztty.Action # 現在のタブを閉じる
---@field CloseCurrentTab fun(options: {confirm: boolean}): laztty.Action # 現在のタブを閉じる
---@field activate_key_table fun(options: {name: string, one_shot?: boolean}): laztty.Action # キーテーブルを有効化する（one_shot 省略時は true）
---@field ActivateKeyTable fun(options: {name: string, one_shot?: boolean}): laztty.Action # キーテーブルを有効化する（one_shot 省略時は true）
---@field pop_key_table fun(): laztty.Action # 有効なキーテーブルを 1 段解除する
---@field PopKeyTable laztty.UnitAction # 有効なキーテーブルを 1 段解除する
---@field release_webview_focus fun(): laztty.Action # WebView から端末へフォーカスを戻す（名前付きセッションは未対応）
---@field ReleaseWebViewFocus laztty.UnitAction # WebView から端末へフォーカスを戻す（名前付きセッションは未対応）
---@field close_current_pane fun(options: {confirm: boolean}): laztty.Action # 現在のペインを閉じる
---@field CloseCurrentPane fun(options: {confirm: boolean}): laztty.Action # 現在のペインを閉じる
---@field reload_configuration fun(): laztty.Action # 設定ファイルを強制再読み込みする（名前付きセッションは未対応）
---@field ReloadConfiguration laztty.UnitAction # 設定ファイルを強制再読み込みする（名前付きセッションは未対応）
---@field disable_default_assignment fun(): laztty.Action # 同じキーの先行割り当てを取り除く互換アクション
---@field DisableDefaultAssignment laztty.UnitAction # 同じキーの先行割り当てを取り除く互換アクション
---@field minimize_window fun(): laztty.Action # ウィンドウを最小化する
---@field MinimizeWindow laztty.UnitAction # ウィンドウを最小化する
---@field toggle_maximize_window fun(): laztty.Action # ウィンドウの最大化を切り替える
---@field ToggleMaximizeWindow laztty.UnitAction # ウィンドウの最大化を切り替える
---@field copy_or_interrupt fun(): laztty.Action # 通常 GUI は選択コピーまたは割り込み、名前付きセッションは常に割り込み
---@field CopyOrInterrupt laztty.UnitAction # 通常 GUI は選択コピーまたは割り込み、名前付きセッションは常に割り込み
---@field increase_font_size fun(): laztty.Action # フォントサイズを 1 段階拡大する
---@field IncreaseFontSize laztty.UnitAction # フォントサイズを 1 段階拡大する
---@field decrease_font_size fun(): laztty.Action # フォントサイズを 1 段階縮小する
---@field DecreaseFontSize laztty.UnitAction # フォントサイズを 1 段階縮小する
---@field reset_font_size fun(): laztty.Action # フォントのズームを元に戻す
---@field ResetFontSize laztty.UnitAction # フォントのズームを元に戻す
---@field toggle_full_screen fun(): laztty.Action # 全画面表示を切り替える
---@field ToggleFullScreen laztty.UnitAction # 全画面表示を切り替える
---@field toggle_backdrop fun(): laztty.Action # Acrylic 背景と透過背景を切り替える
---@field ToggleBackdrop laztty.UnitAction # Acrylic 背景と透過背景を切り替える
---@field set_cursor_color fun(color?: string): laztty.Action # ウィンドウのカーソル色を #RRGGBB で一時上書き（省略または nil で解除）
---@field SetCursorColor fun(color?: string): laztty.Action # ウィンドウのカーソル色を #RRGGBB で一時上書き（省略または nil で解除）

---@class (exact) laztty.UserVarEvent
---@field pane_id integer # 送信元ペインの ID
---@field name string # ユーザー変数名 (UTF-8 1〜128 バイト)
---@field value string # Base64 デコード後の UTF-8 文字列 (最大 4096 バイト)

---@class (exact) laztty.CommandFinishedEvent
---@field pane_id integer # 送信元ペインの ID
---@field exit_code integer # シェルが OSC 133 で通知した終了コード

---@class (exact) laztty.KeyEvent
---@field pane_id integer # 選択中のペインの ID
---@field user_vars table<string, string> # ペインのユーザー変数（OSC 1337;SetUserVar で設定された値）

---@class (exact) laztty.Keymap
---@field set fun(lhs: string, action: laztty.Action|fun(event: laztty.KeyEvent): laztty.Action?, options?: {table: string}) # Neovim 形式で割り当てを登録（config.keys より優先。C/A/M/S/Super と先頭の <leader> が有効。Hyper・Meta は受理されるが現行 GUI 入力で発火しない）

---@class laztty.Module
---@field action laztty.Actions
---@field keymap laztty.Keymap
local laztty = {}

--- 設定用の空テーブルを返す。変えたい項目だけ代入してファイル末尾で return する。
---@return laztty.Config
function laztty.config_builder() end

--- 指定したフォントファミリー名を検証してそのまま返す。
---@param family string
---@return string
function laztty.font(family) end

--- 設定の読み込み中に、OSC 1337;SetUserVar を受けるハンドラを登録する。
--- 対象はフォーカス中のウィンドウで選択中のペインのみ。同名再登録は最後の登録が有効。
---@param name string
---@param handler laztty.Action|fun(event: laztty.UserVarEvent): laztty.Action?
function laztty.on_user_var_set(name, handler) end

--- 設定の読み込み中に、OSC 133 のコマンド終了通知を受けるハンドラを登録する。
--- 対象はフォーカス中のウィンドウで選択中のペインのみ。再登録は最後の登録が有効。
---@param handler fun(event: laztty.CommandFinishedEvent): laztty.Action?
function laztty.on_command_finished(handler) end

return laztty
