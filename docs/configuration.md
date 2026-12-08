# Lua 設定

[設定 API](../guide/docs/config/index.md) に設定ファイルの場所と記入例があります。[キーマップ](../guide/docs/config/keys.md) と [LuaLS の補完](../guide/docs/config/editor.md) も参照してください。

## ペインのユーザー変数でアクションを実行する

`laztty.on_user_var_set(name, handler)` は、指定した名前の `OSC 1337;SetUserVar` を処理する時点で送信元ペインが選択中の場合に動作します。コールバックには `pane_id`、`name`、Base64 デコード後の UTF-8 文字列 `value` が渡ります。同じ値を続けて設定しても毎回呼ばれます。コールバックはアクションまたは `nil` を返せます。[アクション一覧](../guide/docs/config/keys.md#アクション)

以下を `return config` の前に追加すると、`pane_direction` の値が `Right` のときに右隣のペインを選択します。

```lua
local laztty = require 'laztty'

laztty.on_user_var_set('pane_direction', function(event)
  if event.value == 'Right' then
    return laztty.action.activate_pane_direction('Right')
  end
end)
```

送信元ペインの PowerShell で次を実行すると、`Right` を設定できます。

```powershell
[Console]::Write("$([char]27)]1337;SetUserVar=pane_direction=UmlnaHQ=$([char]7)")
```

値による分岐が不要なときは、第 2 引数に `laztty.action.adjust_pane_size('Left', 2)` のようなアクションを直接渡せます。同じ名前を登録し直すと最後の登録が有効になります。

通常起動では、設定を再読み込みすると登録とコールバック内の状態が新しくなります。名前付きセッションでは、GUI を接続し直すと更新した設定を読み込みます。
