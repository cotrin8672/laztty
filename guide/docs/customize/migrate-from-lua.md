# Lua から移行する

laztty の設定は Lua から TypeScript に変わりました。設定ファイルの名前は `laztty.ts` です。旧 `laztty.lua` は読み込まれず、`laztty.lua is no longer supported; move your settings to laztty.ts` と表示されます。ファイルをリネームし、設定を書き換えてください。

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()
local act, map = laztty.action, laztty.keymap

config.default_prog = { 'nu' }
config.font = laztty.font('Cascadia Mono')
config.font_size = 13
config.colors = { background = '#16181a', cursor_bg = '#ffd166' }
config.program_resume = 'ask'
laztty.g.mapleader = '<C-Space>'
map.set('n', '<leader>t', act.spawn_tab())
map.set('n', '<C-h>', function(event)
  if event.user_vars.IS_NVIM == 'true' then return nil end
  return act.activate_pane_direction('left')
end)

return config
```

上の設定は次のように書けます。

```ts
import { action, config, keymap } from "laztty";
import { lazttyDark } from "laztty/themes";

config({
  shell: { program: ["nu"], resume: "ask" },
  font: { family: "Cascadia Mono", size: 13 },
  theme: { ...lazttyDark, background: "#16181a", cursor: "#ffd166" },
});

keymap.leader = "<C-Space>";
keymap.set("n", "<leader>t", action.newTab());
keymap.set("n", "<C-h>", (event) => {
  if (event.pane.userVars.IS_NVIM === "true") return "pass";
  return action.focusPane("left");
});
```

`return config` は不要です。`config()` は設定ファイルの評価中に呼び、複数回呼んだ場合は同じ最上位グループが後の内容で置き換わります。

## 設定項目の対応

| 旧 Lua | TypeScript | 変換の注意 |
| --- | --- | --- |
| `default_prog` | `shell.program` | 文字列の配列 |
| `program_resume` | `shell.resume` | `"off"` / `"ask"` / 規則テーブル / 関数 |
| `program_resume.mode` | `shell.resume.mode` | `"off"` / `"ask"` / `"allowlist"` |
| `program_resume.rules[].executable` | `shell.resume.rules[].executable` | 絶対パス |
| `program_resume.rules[].cwd_under` | `shell.resume.rules[].cwdUnder` | 絶対パス |
| `program_resume.rules[].args[]` | `shell.resume.rules[].args[]` | 固定文字列または `{ type: "uuid" }` |
| `launch_menu` | `shell.launchMenu` | `{ args, cwd?, label? }` の配列 |
| `color_output` | `shell.colorOutput` | `"auto"` / `"always"` / `"never"` |
| `font`（文字列または `laztty.font(...)`） | `font.family` | 文字列 |
| `font_size` | `font.size` | 数値（ポイント） |
| `font_zoom_factor` | `font.zoomFactor` | 数値 |
| `synthetic_bold` | `font.syntheticBold` | 真偽値 |
| `initial_cols` | `window.cols` | 整数 |
| `initial_rows` | `window.rows` | 整数 |
| `start_maximized` | `window.startMaximized` | 真偽値 |
| `window_decorations` | `window.decorations` | `'RESIZE'` → `"resize"`、`'TITLE\|RESIZE'` → `"title-resize"` |
| `win32_system_backdrop` | `window.backdrop` | `'Acrylic'` → `"acrylic"`、`'Disable'` → `"none"` |
| `window_background_opacity` | `window.opacity` | `0`〜`1` |
| `backdrop_toggle_opacity` | `window.toggleOpacity` | `0`〜`1` |
| `status_line.background` | `window.titleBar.background` | `#RRGGBB` |
| `status_line.surface` | `window.titleBar.surface` | `#RRGGBB` |
| `status_line.accent` | `window.titleBar.accent` | `#RRGGBB` |
| `status_line.tab_max_width` | `sidebar.width` | 端末のセル数。`action.resizeSidebar()` でも変えられる |
| `status_line.directory_max_width` | 設定不可（TSX で調整） | サイドバーの `text` に `truncate` を使う |
| `colors.foreground` | `theme.foreground` | テーマの必須項目 |
| `colors.background` | `theme.background` | テーマの必須項目 |
| `colors.split` | `theme.split` | 名前のみ |
| `colors.pane_focus_glow` | `theme.paneFocusGlow` | 名前のみ |
| `colors.ansi` | `theme.palette.black`〜`white` | 名前付きの 8 色 |
| `colors.brights` | `theme.palette.brightBlack`〜`brightWhite` | 名前付きの 8 色 |
| `colors.cursor_fg` | `theme.cursorText` | 名前が変わる |
| `colors.cursor_bg` | `theme.cursor` | 名前が変わる |
| `colors.cursor_border` | `theme.cursorBorder` | 名前のみ |
| `colors.selection_fg` | `theme.selection.foreground` | 入れ子になる |
| `colors.selection_bg` | `theme.selection.background` | 入れ子になる |
| `colors.compose_cursor` | `theme.composeCursor` | 名前のみ |
| `clipboard_read` | `clipboard.read` | `"ask"` / `"allow"` / `"deny"` |
| `report_unmodified_auxiliary_buttons` | `mouse.reportUnmodifiedAuxiliaryButtons` | 名前のみ |
| `default_cursor_style` | `cursor.style` と `cursor.blink` | 下の表を参照 |
| `cursor_blink_rate` | `cursor.blinkInterval` | ミリ秒 |
| `cursor_jump_trail` | `cursor.jumpTrail` | 真偽値 |
| `kitty_graphics.allow_local_media` | `images.allowLocalMedia` | 真偽値 |
| `kitty_graphics.image_storage_mib` | `images.storageMiB` | 整数 1〜256 |
| `laztty.g.mapleader` | `keymap.leader` | 割り当てを登録する前に設定 |
| `laztty.o.timeoutlen` | `keymap.timeout` | ミリ秒 |

`default_cursor_style` は形と点滅の 2 項目に分かれます。

| 旧 `default_cursor_style` | `cursor.style` | `cursor.blink` |
| --- | --- | --- |
| `'BlinkingBlock'` | `"block"` | `true` |
| `'SteadyBlock'` | `"block"` | `false` |
| `'BlinkingBar'` | `"bar"` | `true` |
| `'SteadyBar'` | `"bar"` | `false` |
| `'BlinkingUnderline'` | `"underline"` | `true` |
| `'SteadyUnderline'` | `"underline"` | `false` |

## アクションの対応

旧 Lua の `laztty.action` は TypeScript の `action` に、`laztty.keymap` は `keymap` になります。

| 旧 Lua | TypeScript |
| --- | --- |
| `show_launcher()` | `action.showLauncher()` |
| `spawn_tab()` | `action.newTab()` |
| `spawn_command_in_new_tab(cmd)` | `action.newTab({ args, cwd, label })` |
| `spawn_ssh_in_new_tab({ host })` | `action.newTab({ ssh: host })` |
| `spawn_window()` | `action.newWindow()` |
| `spawn_command_in_new_window(cmd)` | `action.newWindow({ args, cwd, label })` |
| `spawn_ssh_in_new_window({ host })` | `action.newWindow({ ssh: host })` |
| `search()` | `action.search()` |
| `clear_scrollback()` | `action.clearScrollback()` |
| `activate_command_palette()` | `action.commandPalette()` |
| `activate_copy_mode()` | `action.copyMode()` |
| `copy_to()` | `action.copy()` |
| `paste_from()` | `action.paste()` |
| `scroll_by_prompt(n)` | `action.scrollPrompts(n)` |
| `scroll_by_page(n)` | `action.scrollPages(n)` |
| `scroll_by_line(n)` | `action.scrollLines(n)` |
| `send_string(text)` | `action.sendText(text)` |
| `split_pane({ direction = d })` | `action.splitPane(d)` |
| `activate_pane_direction(d)` | `action.focusPane(d)` |
| `adjust_pane_size(d, cells)` または `adjust_pane_size({ dir, cells })` | `action.resizePane(d, cells)` |
| `adjust_sidebar_width(columns)` | `action.resizeSidebar(columns)` |
| `activate_tab_relative(offset)` | `action.activateTabRelative(offset)` |
| `activate_tab(index)` | `action.activateTab(index)` |
| `close_current_tab({ confirm })` | `action.closeTab({ confirm })` |
| `activate_key_table({ name, one_shot })` | `action.activateKeyTable(name, { oneShot: one_shot })` |
| `pop_key_table()` | `action.popKeyTable()` |
| `release_webview_focus()` | `action.releaseWebviewFocus()` |
| `close_current_pane({ confirm })` | `action.closePane({ confirm })` |
| `reload_configuration()` | `action.reloadConfig()` |
| `minimize_window()` | `action.minimizeWindow()` |
| `toggle_maximize_window()` | `action.toggleMaximizeWindow()` |
| `copy_or_interrupt()` | `action.copyOrInterrupt()` |
| `increase_font_size()` | `action.increaseFontSize()` |
| `decrease_font_size()` | `action.decreaseFontSize()` |
| `reset_font_size()` | `action.resetFontSize()` |
| `toggle_full_screen()` | `action.toggleFullScreen()` |
| `toggle_backdrop()` | `action.toggleBackdrop()` |
| `set_cursor_color(color?)` | `action.setCursorColor(color?)` |

方向 `d` は `"left"`・`"right"`・`"up"`・`"down"` の小文字だけで、大文字はエラーです。`closePane()` と `closeTab()` の `confirm` は省略でき、既定は `true` です。`activateKeyTable()` の `oneShot` も省略でき、既定は `true` です。旧 `adjust_pane_size` の表形式は `{ dir, cells }` の並びで、`dir` と `cells` の順に値を入れます。旧 Lua の `keymap.del(mode, lhs, opts)` の第 3 引数は廃止され、`keymap.del(mode, lhs)` になります。

## イベントの対応

| 旧 Lua | TypeScript |
| --- | --- |
| `laztty.on_user_var_set(name, handler)` | `on("userVarChanged", handler)` |
| `laztty.on_command_finished(handler)` | `on("commandFinished", handler)` |
| `event.pane_id` | `event.pane.id` |
| `event.name` / `event.value` | 同じ |
| `event.exit_code` | `event.exitCode` |

`on("userVarChanged", ...)` は名前を指定せず、フォーカス中のウィンドウで選択中のペインからのユーザー変数変更をすべて受け取ります。名前で絞るときはハンドラの中で `event.name` を確認してください。`on` のハンドラは関数だけで、イベントを待つときは `on("userVarChanged", () => action.newTab())` のように関数を渡します。`on()` は同じイベントに複数回登録でき、戻り値の関数を呼ぶとその登録だけを解除します。詳細は [状態とイベント](../reference/api.md#events) を参照してください。

`shell.resume` の関数に渡る `argv` は 0 始まりで、`argv[0]` が実行ファイル名です。

## キー関数の戻り値の違い

旧 Lua ではキー関数が `nil` を返すとキーをそのままペインへ送り、アクションを返すとそのアクションを実行しました。TypeScript では逆に、**何も返さないとキーを消費し**、`"pass"` を返したときだけキーをペインへ送ります。

```ts
import { action, keymap } from "laztty";

keymap.set("n", "<C-h>", (event) => {
  if (event.pane.userVars.IS_NVIM === "true") {
    return "pass";
  }
  return action.focusPane("left");
});
```

キー関数の引数も `event.pane_id` と `event.user_vars` から `event.pane.id` と `event.pane.userVars` に変わりました。キー関数は `Promise`（`async` 関数）を返せず、実行時間の上限は `script.timeLimit`（既定 10 ms）です。イベントハンドラは `async` にでき、その中では `run` でアクションを実行します。イベントハンドラも `undefined` を返すと何もせず、`null` はエラーです。アクションを返したときだけ実行します。

## 移行後の制限

この版では、旧 Lua の `laztty.lua` は読み込めません。`--config-file` で指定するファイルも `.ts` または `.tsx` にしてください。0.6 で廃止された `webview` 項目は使えません。

サイドバーは既定では表示されません。タブ一覧を出すには `laztty/defaults` の `DefaultSidebar` を `config({ sidebar: { render: DefaultSidebar } })` に指定するか、TSX で独自に書きます。詳しくは[サイドバーを作る](sidebar.md)を参照してください。

`status_line.tab_max_width` は `sidebar.width` に、`status_line.directory_max_width` はサイドバーを TSX で書くときの `text` の `truncate` に対応します。`window.titleBar` の色設定は残っています。
