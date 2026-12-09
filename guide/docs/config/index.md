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

## シェル統合

シェルが作業ディレクトリとコマンドの区間を送ると、laztty は分割時のディレクトリ、出力コピー、コマンドの終了結果に使います。

Nushell では `config.nu` でコマンド区間の通知を有効にします。Windows では作業ディレクトリに `osc9_9`、Unix 系の SSH 先では `osc7` を使います。

```nu
$env.config.shell_integration.osc133 = true
# Windows
$env.config.shell_integration.osc9_9 = true
# Unix 系のホスト
# $env.config.shell_integration.osc7 = true
```

PowerShell では `$PROFILE` のプロンプトに作業ディレクトリと終了コードの通知を追加できます。Bash・Zsh・Fish を SSH 先で使う場合は、接続先のシェル設定に追加します。[Nushell の設定項目](https://www.nushell.sh/book/config_reference.html#terminal-integration) · [PowerShell と Unix 系シェルの設定例](https://learn.microsoft.com/en-us/windows/terminal/tutorials/shell-integration#how-to-enable-shell-integration-marks)

## クリップボードの読み取り

ペインのプログラムは OSC 52 でクリップボードへ書き込めます。読み取りの要求は、そのペインを選択してフォーカスしているウィンドウだけが受け付け、`clipboard_read` で扱いを決めます。名前付きセッションでも、要求したペインを表示している GUI の設定に従います。

```lua
config.clipboard_read = 'ask' -- 既定。要求ごとにダイアログで確認する
-- config.clipboard_read = 'allow' -- 確認せずに読ませる
-- config.clipboard_read = 'deny' -- 常に拒否する
```

確認中も画面の更新と出力は止まりません。拒否した要求、確認中に別のペインへ移った要求、ペインやウィンドウを閉じた要求には何も返しません。

## 次に変えるもの

別のファイルを試すには `laztty --config-file .\sample.lua` で起動します。通常ウィンドウでは設定ファイルを保存すると再読み込みされます。編集中のエラーは画面下端に表示され、修正するまで直前の設定で操作を続けられます。起動済みのシェルは維持され、`default_prog` の変更は次に開くタブやペインから適用されます。

- [フォント・背景・カーソル](appearance.md) — 文字を大きくする、背景を透かす、カーソルを点滅させる。
- [キーマップ](keys.md) — よく使う操作を好きなキーに割り当てる。
- [エディター補完](editor.md) — 設定名やカーソル形状を入力候補から選ぶ。
