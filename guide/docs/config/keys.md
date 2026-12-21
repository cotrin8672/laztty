# キーマップとイベント

laztty のキー割り当ては既定で空です。次の例を設定すると Ctrl+Shift+T でタブを開き、F8 で右に分割し、F9 で設定を再読み込みできます。

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()
local act = laztty.action

laztty.keymap.set('n', '<C-S-t>', act.spawn_tab())
laztty.keymap.set('n', '<F8>', act.split_pane { direction = 'right' })
laztty.keymap.set('n', '<F9>', act.reload_configuration())
return config
```

## キーとモードの指定

`keymap.set(mode, lhs, rhs, opts?)` の `lhs` は押すキー、`rhs` は実行する操作です。たとえば `'<C-x>t'` は Ctrl+X の後に T を押す **2 打鍵**です。

| 指定 | 意味 |
| --- | --- |
| モード | `'n'` または `''` は通常の割り当て。名前（例: `'resize'`）を指定すると、そのキーテーブルが有効な間だけ使える。モードの配列で複数に登録できる。Neovim の `i/v/x/s/o/t/c` モードには対応しない |
| 修飾キー | `<C-x>` は Ctrl、`<S-x>` は Shift、`<A-x>` と `<M-x>` は Alt、`<D-x>` は Windows キー |
| 特殊キー | 例: `<CR>`、`<Esc>`、`<BS>`、`<Del>`、`<Tab>`、`<Space>`、`<Up>`、`<F1>`〜`<F24>`。山括弧内は大小文字を区別しない。`<lt>` は `<`、`<Bslash>` はバックスラッシュ、`<Bar>` は縦線 |
| 操作 | アクション、[Lua 関数](#key-functions)、またはペインへ送るキー列。たとえば文字列 `'<CR>'` は Enter を送り、`act.send_string('<CR>')` は 4 文字をそのまま送る |
| オプション | `desc` はコマンドパレットに表示する説明。`unique = true` は同じモードにすでに割り当てがあればエラー。指定しなければ後の割り当てで置き換える |

送るキー列の記号は、配列に依存する `<S-1>` ではなく、送信したい文字（例: `!`）で指定します。押すキー（左辺）には `<S-1>` を使えます。名前付きテーブルの `desc` は、パレットに `resize: h` のようにテーブル名付きで表示されます。

削除は `laztty.keymap.del('n', '<F9>')` のようにモードとキーを指定します。Alt+F4 は未設定ならウィンドウを閉じ、割り当てればその操作を実行します。WebView にフォーカスがあるとき、コピーと貼り付けは WebView に渡します。

ページの入力欄では `jk` のような通常のキーから始まる列は横取りしません。`j` は待ち時間なしでページに入り、`jk` の割り当ては端末にフォーカスがあるときだけ働きます。WebView の上でも列を使うなら、Ctrl・Alt・Windows キーとの組み合わせか F1〜F24 で始めます。ページでは同じキーに単独と続きの両方があれば単独を優先し、端末では従来どおり長い列を待ちます。

### Leader と名前付きキーテーブル

`<leader>` は**割り当てを登録した時点**の `mapleader` に展開されるので、必ず先に設定します。既定はバックスラッシュです。キー列の次の打鍵を待つ時間は `timeoutlen`（ミリ秒、既定は 1000）です。

```lua
local laztty = require 'laztty'
local act, map = laztty.action, laztty.keymap
laztty.g.mapleader = '<C-Space>'
laztty.o.timeoutlen = 700
map.set('resize', 'h', act.adjust_pane_size('left', 2))
map.set('n', '<leader>r', act.activate_key_table { name = 'resize', one_shot = true },
  { desc = 'ペイン幅を調整' })
return {}
```

Ctrl+Space → R → H の順に押すとペイン幅が変わり、通常の割り当てに戻ります。

## Leader で分割し、Alt でペインを移動する

次の設定では Ctrl+Q の後に h / j / k / l を押すと左・下・上・右に分割します。Alt と同じ文字を同時に押すと、その方向のペインへ移動します。Ctrl+Shift+T は新しいタブを開きます。

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()
local act, map = laztty.action, laztty.keymap
laztty.g.mapleader = '<C-q>'
config.colors = { compose_cursor = '#ffbd5e' }

for key, direction in pairs({ h = 'left', j = 'down', k = 'up', l = 'right' }) do
  map.set('n', '<leader>' .. key, act.split_pane { direction = direction })
  map.set('n', '<M-' .. key .. '>', act.activate_pane_direction(direction))
end
map.set('n', '<C-S-t>', act.spawn_tab())
return config
```

## キーに関数を割り当てる { #key-functions }

`map.set` の第 3 引数（`rhs`）には、アクションの代わりに関数も指定できます。キーを押すたびに、**フォーカス中のウィンドウで選択しているペイン**の状態を受け取って呼び出されます。引数には整数の `event.pane_id` と、ペインのユーザー変数を名前から値へ引ける表 `event.user_vars` が渡ります。関数は実行するアクションを返すか、`nil` を返してキーをそのままペインへ送ります。

次の設定では、Neovim が動いているペインでは Ctrl+h / j / k / l を Neovim に渡し、それ以外のペインでは laztty のペインを移動します。Neovim 側では [smart-splits.nvim 連携](https://github.com/cotrin8672/laztty/blob/dev/integrations/neovim/README.md) が `IS_NVIM` を設定し、Neovim のウィンドウの端で laztty のペインへ移ります。

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()
local act, map = laztty.action, laztty.keymap

for key, direction in pairs({ h = 'left', j = 'down', k = 'up', l = 'right' }) do
  map.set('n', '<C-' .. key .. '>', function(event)
    if event.user_vars.IS_NVIM == 'true' then
      return nil
    end
    return act.activate_pane_direction(direction)
  end)
end

return config
```

- `event.user_vars` には、ペインのプログラムが `OSC 1337;SetUserVar` で設定した値が Base64 デコード後の文字列で入ります。設定されていない名前は `nil` です。キーテーブルや `<leader>` 付きの割り当てにも関数を指定できます。
- 関数はキー入力の処理中に同期で呼び出されます。実行時間の上限は 10 ms で、超えた場合やエラー・アクション以外の戻り値の場合は、タイトルバーにエラーを表示してキーをペインへ送ります。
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
map.set('n', '<C-S-1>', act.spawn_ssh_in_new_tab { host = 'devbox' })
map.set('n', '<C-S-2>', act.spawn_ssh_in_new_window { host = 'devbox' })
map.set('n', '<F8>', act.split_pane { direction = 'right' })
return config
```

`host` には `~/.ssh/config` の `Host` 名を指定します。半角英数字とピリオド、アンダースコア、ハイフンが使えます。先頭はハイフン以外にします。開いたタブにはホスト名が表示され、F8 を押すと同じ接続先への新しい SSH シェルが開きます。`spawn_ssh_in_new_window` を使うと、別のセッションで SSH 接続を開きます。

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

全 **38 アクション**（`set_cursor_color` を含む）の引数・範囲・動作およびイベント 2 API の契約は、専用ページに用途別でまとめています。

- [アクション・イベント一覧（全 38 種 + イベント 2 API）](actions.md)
- [設定項目リファレンス（キーマップ）](reference.md#keymaps)
- [エディター補完（LuaLS）](editor.md)
