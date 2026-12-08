# はじめての設定

起動時に `laztty.lua` を読み込みます。ファイルがない場合は組み込みの外観と起動設定を使います。laztty のキー割り当ては初期状態では空です。

## 最初の laztty.lua

Lua 版の設定ファイルは `%USERPROFILE%\.config\laztty\laztty.lua` とします。次の例は新しいタブで Nushell を起動し、文字の大きさを 13 ポイントにします。

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()

config.default_prog = { 'nu' }
config.font_size = 13

return config
```

`config_builder()` で設定を作り、変えたい項目だけ代入して、最後に `return config` で渡します。引数付きで起動するときは `{ 'pwsh', '-NoLogo' }` のように、実行ファイルと引数を別々の文字列にします。最初の要素には実行ファイル名またはパスが必要です。省略すると既定のシェルを使います。

## 次に変えるもの

別のファイルを試すには `laztty --config-file .\sample.lua` で起動します。通常ウィンドウでは設定ファイルを保存すると再読み込みされます。編集中のエラーは画面下端に表示され、修正するまで直前の設定で操作を続けられます。起動済みのシェルは維持され、`default_prog` の変更は次に開くタブやペインから適用されます。

- [フォント・背景・カーソル](appearance.md) — 文字を大きくする、背景を透かす、カーソルを点滅させる。
- [キーマップ](keys.md) — よく使う操作を好きなキーに割り当てる。
- [エディター補完](editor.md) — 設定名やカーソル形状を入力候補から選ぶ。
