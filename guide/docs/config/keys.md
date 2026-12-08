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

`key` は押すキー、`mods` は同時に押す修飾キーです。初版では英字・数字・F1〜F12 を対象にし、修飾キーには `CTRL`、`SHIFT`、`ALT` を使います。複数なら `|` でつなぎ、単独キーなら `mods` を省略します。割り当てを取り消すには該当する行を削除して保存します。

## 初版のアクション

| 書き方 | 結果 |
| --- | --- |
| `act.SpawnTab` | 新しいタブを開く |
| `act.SplitPane { direction = 'Right' }` | 指定方向にペインを分割する。`Left`、`Right`、`Up`、`Down` から選択 |
| `act.ReloadConfiguration` | 設定ファイルを再読み込みする |

引数のないアクションはそのまま渡します。方向などの引数が必要なアクションは、テーブルを渡して割り当てを作ります。
