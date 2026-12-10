# キーマップとイベント

laztty のキー割り当ては既定で空です。次の例を設定すると Ctrl+Shift+T でタブを開き、F8 で右に分割し、F9 で設定を再読み込みできます。

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()
local act = laztty.action

config.keys = {
  { key = 't', mods = 'CTRL|SHIFT', action = act.spawn_tab() },
  { key = 'F8', action = act.split_pane { direction = 'right' } },
  { key = 'F9', action = act.reload_configuration() },
}

return config
```

同じ割り当てを Neovim 形式の `keymap.set` でも書けます。`<M-x>` は Alt+X、`<Super-y>` は Windows キー+Y です。Alt+F4 は未設定ならウィンドウを閉じ、割り当てればその操作を実行します。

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
map.set('-', act.adjust_sidebar_width(-2), { table = 'resize' })
return config
```

## 書き方・優先順位・修飾キーの制約

- `map.set(lhs, action)` は通常の割り当て、第 3 引数の `{ table = '名前' }` は名前付きキーテーブル内の割り当てです。`map.set` は設定ファイルの読み込み中に登録した内容を、返されたテーブルの `config.keys` / `config.key_tables` の末尾へ追加するため、同じキーでは `config.keys` より `map.set` が優先します。
- 先に登録した同じキーの割り当てを打ち消すには `act.disable_default_assignment()` を使えます（laztty 自体に既定のキー割り当てはないため、自分の設定内の先行割り当てを取り除く動作になります）。
- 通常 GUI で WebView にフォーカスがあるときも大半のショートカットは laztty が処理しますが、`copy_to`・`copy_or_interrupt`・`paste_from` は WebView 側の標準クリップボード操作へ、[関数を割り当てたキー](#key-functions)は WebView へ渡します。

| 項目 | 指定できる値 |
| --- | --- |
| 有効な修飾キー（`mods`） | `CTRL`（`CONTROL`）、`SHIFT`、`ALT`（`M`）、`SUPER`（`WIN`・`WINDOWS`）、`LEADER`（`keys` のみ。`key_tables` 内と `leader` 自体には指定不可）、`NONE` |
| 有効な修飾キー（`keymap.set`） | `<C-...>` / `<Ctrl-...>` / `<Control-...>`、`<A-...>` / `<M-...>` / `<Alt-...>`、`<S-...>` / `<Shift-...>`、`<Super-...>` / `<Win-...>` / `<Windows-...>`、先頭の `<leader>` |
| 対応するキー名（大文字小文字不問） | 英数字 `A`〜`Z`・`0`〜`9`、`F1`〜`F24`、`Enter`、`Tab`、`Esc`（`Escape`）、`Space`、`Insert`、`Delete`、`Home`、`End`、`Backspace`、`PageUp`、`PageDown`、`Up`（`UpArrow`）、`Down`（`DownArrow`）、`Left`（`LeftArrow`）、`Right`（`RightArrow`）、`+`、`=`、`-`、`Add`、`Subtract`、`Numpad0`（`keymap.set` では `<CR>`・`<Return>`・`<BS>`・`<Del>`・`<Ins>` も可） |

!!! warning "`HYPER` と `META` の制約"
    `mods` の `HYPER`・`META` や `keymap.set` の `<Hyper-...>`・`<Meta-...>` は構文上エラーにならず受理されますが、現行の Windows GUI キー入力が判定する修飾キーは **Ctrl・Shift・Alt・Super（Win）** の 4 種のみです。`HYPER` または `META` を要求する割り当てや `leader` は現行の GUI 入力では発火しません。

## Leader で分割し、Alt でペインを移動する

次の設定では Ctrl+Q の後に h / j / k / l を押すと左・下・上・右に分割します。Alt と同じ文字を同時に押すと、その方向のペインへ移動します。Ctrl+Shift+T は新しいタブを開きます。

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()
local act, map = laztty.action, laztty.keymap
config.leader = { key = 'q', mods = 'CTRL', timeout_milliseconds = 1000 }
config.colors = { compose_cursor = '#ffbd5e' }

for key, direction in pairs({ h = 'left', j = 'down', k = 'up', l = 'right' }) do
  map.set('<leader>' .. key, act.split_pane { direction = direction })
  map.set('<M-' .. key .. '>', act.activate_pane_direction(direction))
end
map.set('<C-S-t>', act.spawn_tab())
return config
```

## キーに関数を割り当てる { #key-functions }

`config.keys`・`config.key_tables` の `action` と `map.set` の第 2 引数には、アクションの代わりに関数も指定できます。キーを押すたびに、**フォーカス中のウィンドウで選択しているペイン**の状態を受け取って呼び出されます。引数には整数の `event.pane_id` と、ペインのユーザー変数を名前から値へ引ける表 `event.user_vars` が渡ります。関数は実行するアクションを返すか、`nil` を返してキーをそのままペインへ送ります。

次の設定では、Neovim が動いているペインでは Ctrl+h / j / k / l を Neovim に渡し、それ以外のペインでは laztty のペインを移動します。Neovim 側では [smart-splits.nvim 連携](https://github.com/cotrin8672/laztty/blob/dev/integrations/neovim/README.md) が `IS_NVIM` を設定し、Neovim のウィンドウの端で laztty のペインへ移ります。

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()
local act, map = laztty.action, laztty.keymap

for key, direction in pairs({ h = 'left', j = 'down', k = 'up', l = 'right' }) do
  map.set('<C-' .. key .. '>', function(event)
    if event.user_vars.IS_NVIM == 'true' then
      return nil
    end
    return act.activate_pane_direction(direction)
  end)
end

return config
```

- `event.user_vars` には、ペインのプログラムが `OSC 1337;SetUserVar` で設定した値が Base64 デコード後の文字列で入ります。設定されていない名前は `nil` です。キーテーブルや `<leader>` 付きの割り当てにも関数を指定できます。
- 関数はキー入力の処理中に同期で呼び出されます。実行時間の上限は 10 ms で、超えた場合やエラー・アクション以外の戻り値の場合は、エラーを表示してキーをペインへ送ります（通常 GUI は画面下端、名前付きセッションはタイトルバー）。
- 関数を割り当てていないキーは Lua を呼び出しません。
- WebView にフォーカスがあるときは関数を呼び出さず、キーを WebView へ渡します（Leader の後やキーテーブル内のキーは消費します）。キーリピートとエラー時の扱いは[アクション・イベント一覧](actions.md#key-functions)を参照してください。
- smart-splits.nvim 連携は Neovim の中断・終了時に `IS_NVIM` を空文字列にします。Lua では空文字列も真として扱われるため、`if event.user_vars.IS_NVIM then` ではなく `== 'true'` で判定してください。
- シェルが OSC 133 のプロンプト開始を送ると、そのペインの `IS_NVIM` を消します。Neovim が終了処理を経ずに終わっても、シェルに戻れば通常のペイン移動に戻ります。

## ペインのユーザー変数でアクションを実行する { #user-var-actions }

設定の読み込み中に `laztty.on_user_var_set(name, handler)` を登録すると、**フォーカス中のウィンドウで選択しているペイン**が送った `OSC 1337;SetUserVar` でアクションを実行できます。コールバックには整数の `event.pane_id`、文字列の `event.name` と Base64 デコード後の UTF-8 文字列 `event.value` が渡ります。コールバックは実行するアクションまたは `nil` を返します。

次の設定では、値が `split-right` のときに右へ分割し、それ以外は無視します。

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()

laztty.on_user_var_set('laztty_cmd', function(event)
  if event.value == 'split-right' then
    return laztty.action.split_pane { direction = 'Right' }
  end
  return nil
end)

return config
```

選択中のペインの PowerShell で次を実行すると試せます（`c3BsaXQtcmlnaHQ=` は `split-right` の Base64 です）。

```powershell
[Console]::Write("$([char]27)]1337;SetUserVar=laztty_cmd=c3BsaXQtcmlnaHQ=$([char]7)")
```

毎回同じ操作をする場合は、第 2 引数にアクションを直接渡せます。名前は UTF-8 で 1〜128 バイトとし、`;`、`=`、制御文字を含めずに指定します。同じ名前を登録し直すと最後の登録が有効になります。同じ値の連続通知も個別に処理されます。登録・キュー・タイムアウト・エラー表示の契約は [アクション・イベント一覧（イベント API）](actions.md#events) と [LuaLS の型定義](../types/laztty.lua) の `laztty.UserVarEvent` を参照してください。

## SSH プロファイルを開く { #ssh-profiles }

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()
local act, map = laztty.action, laztty.keymap
map.set('<C-S-1>', act.spawn_ssh_in_new_tab { host = 'devbox' })
map.set('<C-S-2>', act.spawn_ssh_in_new_window { host = 'devbox' })
map.set('<F8>', act.split_pane { direction = 'right' })
return config
```

`host` には `~/.ssh/config` の `Host` 名を指定します。半角英数字とピリオド、アンダースコア、ハイフンが使えます。先頭はハイフン以外にします。開いたタブにはホスト名が表示され、F8 を押すと同じ接続先への新しい SSH シェルが開きます。`spawn_ssh_in_new_tab` は名前付きセッションでも使えます（`spawn_ssh_in_new_window` は通常 GUI のみ）。

## コマンドの終了通知 { #command-finished }

設定の読み込み中に `laztty.on_command_finished(handler)` を登録すると、**フォーカス中のウィンドウで選択しているペイン**の終了コードを Lua で受け取れます。シェルが OSC 133 の実行開始と終了コードを送ったときに呼び出され、`event.pane_id` と `event.exit_code` が整数で渡ります（履歴検索などの入力取り消しは対象外）。コールバックはアクションまたは `nil` を返します。複数回呼ぶと最後の登録が有効になり、関数のみ登録できます。

ウィンドウのカーソル色を終了コードに応じて変えるには、設定に次のハンドラを追加します。`set_cursor_color()` は通常のカーソル色に戻します。

```lua
local laztty = require 'laztty'

laztty.on_command_finished(function(event)
  local color = event.exit_code == 0 and '#9ad794' or '#f07878'
  return laztty.action.set_cursor_color(color)
end)
```

シェル側で OSC 133 を有効にする手順は [はじめての設定（シェル統合）](index.md#shell-integration) を参照してください。

## 全アクションとイベントの仕様を引く

全 **39 アクション**（`set_cursor_color` を含む）の引数・範囲・名前付きセッションでの対応可否（未対応 11 種と `CopyOrInterrupt` のモード差）およびイベント 2 API の契約は、専用ページに用途別でまとめています。

- [アクション・イベント一覧（全 39 種 + イベント 2 API）](actions.md)
- [設定項目リファレンス（`keys`・`key_tables`・`leader`）](reference.md#keymaps)
- [エディター補完（LuaLS）](editor.md)
