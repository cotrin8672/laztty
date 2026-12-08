# キーマップ

laztty のキー割り当ては既定で空です。次の例を設定すると Ctrl+Shift+T でタブを開き、F8 で右に分割し、F9 で設定を再読み込みできます。

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()
local act = laztty.action

config.keys = {
  { key = 't', mods = 'CTRL|SHIFT', action = act.SpawnTab },
  { key = 'F8', action = act.SplitPane { direction = 'Right' } },
  { key = 'F9', action = act.ReloadConfiguration },
}

return config
```

同じ割り当てを Neovim 形式でも書けます。`<M-x>` は Alt+X、`<Super-y>` は Windows キー+Y です。Alt+F4 は未設定ならウィンドウを閉じ、割り当てればその操作を実行します。

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()
local act, map = laztty.action, laztty.keymap
config.leader = { key = 'Space', mods = 'CTRL', timeout_milliseconds = 1000 }
map.set('<C-S-t>', act.spawn_tab())
map.set('<leader>h', act.split_pane { direction = 'right' })
map.set('<Super-y>', act.send_string('hello'))
map.set('<leader>r', act.activate_key_table { name = 'resize', one_shot = true })
map.set('h', act.adjust_pane_size('left', 2), { table = 'resize' })
return config
```

`map.set(lhs, action)` は通常の割り当て、第三引数の `{ table = '名前' }` はキーテーブル内の割り当てです。`config.keys` と併用した場合は `map.set` の割り当てが優先します。修飾キーは Ctrl、Shift、Alt、Super、Hyper、Meta を区別します。英数字、F1〜F24、矢印や Enter などの名前付きキーが使えます。

## Leader で分割し、Alt でペインを移動する

次の設定では Ctrl+Q の後に h / j / k / l を押すと左・下・上・右に分割します。Alt と同じ文字を同時に押すと、その方向のペインへ移動します。Ctrl+Shift+T は新しいタブを開きます。

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()
local act, map = laztty.action, laztty.keymap
config.leader = { key = 'q', mods = 'CTRL', timeout_milliseconds = 1000 }
config.colors = { compose_cursor = '#ffbd5e' }

for key, direction in pairs({ h = 'Left', j = 'Down', k = 'Up', l = 'Right' }) do
  map.set('<leader>' .. key, act.SplitPane { direction = direction })
  map.set('<M-' .. key .. '>', act.ActivatePaneDirection(direction))
end
map.set('<C-S-t>', act.SpawnTab)
return config
```

## SSH プロファイルを開く

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()
local act, map = laztty.action, laztty.keymap
map.set('<C-S-1>', act.SpawnSshInNewTab { host = 'devbox' })
map.set('<C-S-2>', act.SpawnSshInNewWindow { host = 'devbox' })
map.set('<F8>', act.SplitPane { direction = 'Right' })
return config
```

`host` には `~/.ssh/config` の `Host` 名を指定します。半角英数字とピリオド、アンダースコア、ハイフンが使えます。先頭はハイフン以外にします。開いたタブにはホスト名が表示され、F8 を押すと同じ接続先への新しい SSH シェルが開きます。`SpawnSshInNewTab` は名前付きセッションでも使えます。

## アクション

各操作に snake_case の関数と PascalCase の別名があります。引数と補完候補は [LuaLS の型定義](../types/laztty.lua) に掲載しています。

- `act.show_launcher()`
- `act.spawn_tab()`
- `act.spawn_command_in_new_tab(command)`
- `act.spawn_ssh_in_new_tab({ host = 'devbox' })`
- `act.spawn_window()`
- `act.spawn_command_in_new_window(command)`
- `act.spawn_ssh_in_new_window({ host = 'devbox' })`
- `act.search(source)`
- `act.clear_scrollback(target)`
- `act.activate_command_palette()`
- `act.activate_copy_mode()`
- `act.copy_to(target)`
- `act.paste_from(target)`
- `act.scroll_by_prompt(prompts)`
- `act.scroll_by_page(pages)`
- `act.scroll_by_line(lines)`
- `act.send_string(text)`
- `act.split_pane(options)`
- `act.activate_pane_direction(direction)`
- `act.adjust_pane_size(direction, cells)`
- `act.activate_tab_relative(offset)`
- `act.activate_tab(index)`
- `act.close_current_tab(options)`
- `act.activate_key_table(options)`
- `act.pop_key_table()`
- `act.release_webview_focus()`
- `act.close_current_pane(options)`
- `act.reload_configuration()`
- `act.disable_default_assignment()`
- `act.minimize_window()`
- `act.toggle_maximize_window()`
- `act.copy_or_interrupt()`
- `act.increase_font_size()`
- `act.decrease_font_size()`
- `act.reset_font_size()`
- `act.toggle_full_screen()`
- `act.toggle_backdrop()`
