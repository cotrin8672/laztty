# エディター補完

LuaLS 向けの型定義を読み込むと、`config.` に続く設定項目、アクション名、カーソル形状をエディターから引けます。`laztty.on_user_var_set` のコールバック引数も `laztty.UserVarEvent` として補完されます。[使い方](keys.md#user-var-actions)

1. [型定義 laztty.lua](../types/laztty.lua) （配布 ZIP では `types/laztty.lua`）を設定フォルダー内の `types/laztty.lua` に置きます。自分が編集する設定ファイルはフォルダー直下の `laztty.lua` です。
2. 同じ設定フォルダーの直下に次の `.luarc.json` を置きます。
3. Lua Language Server を使うエディターで設定フォルダーを開き、自分の設定で `local config = require('laztty').config_builder()` と書きます。`config.` に続けて補完を呼び出すと `font_size` などが候補になります。

```json
{
  "workspace.library": ["./types"]
}
```

## 型ヒントの仕組み

型定義の先頭の `---@meta laztty` はエディター用のモジュール名を指定します。`config_builder()` の戻り値を `---@return laztty.Config` と宣言し、設定項目を `---@field` でその型に結び付けます。形状のように候補が決まる値には文字列リテラルの集合を使います。数値の範囲や色の書式はリファレンスに示し、実装時に読み込み側でも検証します。[LuaLS の定義ファイル](https://luals.github.io/wiki/definition-files/)
