# エディター補完

LuaLS に型定義を読み込ませると、`config.` で設定名、`laztty.action.` でアクションを探せます。色・キーテーブル・イベント引数にも型が付きます。型定義は補完用です。端末を起動するために読み込む必要はありません。

1. [型定義 laztty.lua](../types/laztty.lua)（配布 ZIP では `types/laztty.lua`）を設定フォルダー内の `types/laztty.lua` に置きます。自分が編集する設定ファイルはフォルダー直下の `laztty.lua` です。
2. 同じ設定フォルダーの直下に次の `.luarc.json` を置きます。
3. Lua Language Server を使うエディターで設定フォルダーを開き、自分の設定で `local config = require('laztty').config_builder()` と書きます。`config.` に続けて補完を呼び出すと `font_size` や `status_line` などが候補になります。

```json
{
  "workspace.library": ["./types"]
}
```

## 型ヒントの仕組みと確認先

型定義の先頭の `---@meta laztty` はエディター用のモジュール名を指定します。`config_builder()` の戻り値を `---@return laztty.Config` と宣言し、`---@class (exact)` で未定義フィールドのタイプミスを警告できるようにしています。カーソル形状や背景素材のように候補が決まる値には文字列リテラルの集合を使います。

数値の範囲、`#RRGGBB` 形式、設定の反映時期は各リファレンスにまとめています。[設定項目リファレンス](reference.md) · [アクション・イベント一覧](actions.md) · [LuaLS の定義ファイル](https://luals.github.io/wiki/definition-files/)
