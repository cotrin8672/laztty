# Lua 設定

laztty は起動時に Lua 5.4 で設定ファイルを実行します。通常は `%USERPROFILE%\.config\laztty\laztty.lua` を読みます。`XDG_CONFIG_HOME` を設定している環境では、その下の `laztty\laztty.lua` を使います。ファイルがなければ組み込みの設定で起動します。設定ファイルの場所は `--config-file` で指定でき、`--no-config` を指定すると組み込み設定と CLI 引数だけを使います。

```powershell
cargo run --locked -p laztty -- --config-file examples/laztty.lua
cargo run --locked -p laztty -- --config-file examples/laztty.lua --decorations full -- cmd.exe /d
```

1 行目の例は Nushell、UDEV Gothic 35NFLG 11 pt、タイトルバーなし、透過率 100% の Acrylic を指定します。2 行目は同じファイルを読み、装飾と起動コマンドを引数で上書きします。設定項目は CLI 引数、Lua ファイル、組み込み値の順で優先されます。

## 設定テーブル

`local laztty = require 'laztty'` でモジュールを取得し、`laztty.config_builder()` で作ったテーブルをファイルの最後に `return` します。通常の Lua テーブルも使えます。設定と同じディレクトリの Lua ファイルは `require 'モジュール名'` で読み込めます。`laztty.config_dir` は設定ファイルの親ディレクトリです。

| フィールド | 値と挙動 |
| --- | --- |
| `default_prog` | 実行ファイル名から始まる文字列の配列。各引数を個別の要素にします。既定は環境変数 `COMSPEC`、未設定なら `cmd.exe`。 |
| `color_output` | 新しい子プロセスに渡す `NO_COLOR` を制御します。既定の `'auto'` は親の `TERM=dumb` のときだけ `NO_COLOR` を取り除き、ほかの環境では親の値を継承します。`'always'` は親の端末にかかわらず `NO_COLOR` を取り除き、`'never'` は `NO_COLOR=1` を渡します。パイプやファイルへの色出力は各 CLI の判定に従います。変更は次の起動時に反映されます。 |
| `font`, `font_size` | `laztty.font('ファミリー名')` または文字列と、0 より大きく 256 以下のポイント数。既定は 12 pt。 |
| `window_decorations` | 既定の `'RESIZE'` は枠でサイズ変更、Alt ドラッグで移動、Alt+F4 で終了。`'TITLE \| RESIZE'` または `'FULL'` は標準タイトルバーを表示。 |
| `window_background_opacity` | 0.0（透明）〜 1.0（不透明）。既定の背景色に適用し、文字と明示的な ANSI 背景色は不透明に描画。 |
| `win32_system_backdrop` | `'Disable'`（既定）または `'Acrylic'`。Acrylic は Windows 11 ビルド 22621 以降で Windows の透明効果を使用。アクティブな間は背面がぼけ、別ウィンドウへフォーカスを移すと Windows が単色の背景に切り替えることがあります。 |
| `colors` | `foreground` と `background` は `'#RRGGBB'`。標準 8 色を `ansi`、高輝度 8 色を `brights` 配列で個別に設定可能。 |
| `keys` | キー割り当ての配列。同じキーと修飾キーの組み合わせは後の割り当てが優先。 |

## キー操作

Lua Language Server の `workspace.library` にこのリポジトリの `docs/lua` を加えると、`require 'laztty'` の補完と設定型を参照できます。

```lua
local laztty = require 'laztty'
local act = laztty.action
local config = laztty.config_builder()
config.keys = {
  { key = 'c', mods = 'CTRL|SHIFT', action = act.CopyTo 'Clipboard' },
  { key = 'v', mods = 'CTRL|SHIFT', action = act.PasteFrom 'Clipboard' },
  { key = 'PageUp', mods = 'SHIFT', action = act.ScrollByPage(-1) },
  { key = 'F8', action = act.SendString 'git status\r' },
  { key = 'F9', action = act.ReloadConfiguration },
  { key = 'F11', action = act.ToggleMaximizeWindow },
  { key = 'w', mods = 'CTRL|SHIFT', action = act.CloseCurrentPane { confirm = true } },
}
return config
```

キー名には英数字、F1〜F24、Enter、Tab、Escape、Space、Insert、Delete、Home、End、Backspace、PageUp、PageDown、UpArrow、DownArrow、LeftArrow、RightArrow を指定できます。修飾キーは `CTRL`、`ALT`、`SHIFT` を `|` で連結します。修飾キーなしは `mods` を省略します。

既定の割り当ては Ctrl+Shift+C で選択文字列のコピー、Ctrl+Shift+V または Shift+Insert で貼り付け、Shift+PageUp / PageDown でスクロール、Ctrl+Shift+R で再読み込みです。`ScrollByLine(n)` と `ScrollByPage(n)` は負数で履歴側、正数で最新の出力側に移動します。`MinimizeWindow` でウィンドウを最小化し、`DisableDefaultAssignment` でそのキーの組み込み割り当てを外せます。

## 再読み込みとイベント

メインの設定ファイルを保存すると、開いているウィンドウにフォント、色、背景、装飾、キー割り当てを反映します。別ファイルとして読み込んだ Lua モジュールだけを編集した場合は Ctrl+Shift+R で再読み込みします。起動済みのシェルと作業内容は維持され、`default_prog` は次に起動するウィンドウに適用されます。実行中に構文エラーや設定値のエラーがあると、従来の設定で動作を続け、末尾の行にエラーを表示します。修正したファイルを保存すると表示が消えます。

`laztty.on('config-loaded', function(config) ... end)` は読み込みのたび、`laztty.on('gui-startup', function(config) ... end)` は起動時のみ実行されます。コールバックは登録順に呼ばれ、引数にはファイルが返した設定テーブルが渡されます。設定値の検証とウィンドウへの適用はコールバックの後に行います。
