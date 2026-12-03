# Lua 設定

laztty は起動時に Lua 5.4 で設定ファイルを実行します。通常は `%USERPROFILE%\.config\laztty\laztty.lua` を読みます。`XDG_CONFIG_HOME` を設定している環境では、その下の `laztty\laztty.lua` を使います。ファイルがなければ [同梱プロファイル](../examples/laztty.lua) が有効になり、最大化した Acrylic のウィンドウで Nushell を開きます。`--config-file` は別の Lua を指定し、`--no-config` は以下の表にある未指定時の基本値で起動します。自分の設定に同梱プロファイルを引き継ぐ場合は、このファイルをコピーして編集できます。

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
| `synthetic_bold` | 指定書体に収録された単色の文字では通常字形から太字を合成する。同梱プロファイルで有効。省略または false で DirectWrite が太字の書体を選ぶ。 |
| `window_decorations` | 既定の `'RESIZE'` は枠でサイズ変更、下部ステータスバーの左ドラッグまたは本文の Ctrl+Shift+左ドラッグで移動、Alt+F4 で終了。`'TITLE \| RESIZE'` または `'FULL'` は標準タイトルバーを表示。 |
| `window_background_opacity` | 0.0（透明）〜 1.0（不透明）。既定の背景色に適用し、文字と明示的な ANSI 背景色は不透明に描画。 |
| `win32_system_backdrop` | `'Disable'`（既定）または `'Acrylic'`。Acrylic は Windows 11 ビルド 22621 以降で Windows の透明効果を使用。アクティブな間は背面がぼけ、別ウィンドウへフォーカスを移すと Windows が単色の背景に切り替えることがあります。 |
| `colors` | `foreground` と `background` は `'#RRGGBB'`。標準 8 色を `ansi`、高輝度 8 色を `brights` 配列で個別に設定可能。 |
| `keys` | キー割り当ての配列。同じキーと修飾キーの組み合わせは後の割り当てが優先。 |
| `start_maximized` | true で起動時に最大化。同梱プロファイルで有効。 |
| `show_status_line` | 下端にモード、作業フォルダー、プロセスアイコン、接続先などを表示する。同梱プロファイルは有効、未指定は無効。設定を保存すると同じシェルで表示と行数が切り替わる。 |
| `initial_cols`, `initial_rows` | 起動時の通常ウィンドウの列数・行数。最大化して起動した場合は最初に最大化を解除したときのサイズになる。同梱プロファイルは 80 列 × 25 行、未指定時は 100 列 × 30 行。 |
| `default_cursor_style`, `cursor_blink_rate` | 点滅の有無と形状を `BlinkingBlock`、`SteadyBlock`、`BlinkingBar`、`SteadyBar`、`BlinkingUnderline`、`SteadyUnderline` から選ぶ。点滅間隔はミリ秒。同梱プロファイルは 500 ms。アプリが指定したカーソル形状も反映。 |

`colors` の `cursor_fg`、`cursor_bg`、`cursor_border`、`compose_cursor` でカーソルを、`selection_fg` と `selection_bg` で選択範囲を配色できます。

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

同梱設定では `Ctrl+Q` に続けて 1 秒以内に `x` を押すと、ペインの終了確認が開きます。取り消すと、元のシェルで入力を続けられます。`config.leader = { key = 'q', mods = 'CTRL', timeout_milliseconds = 1000 }` で先頭のキーと待ち時間を設定し、続くキーの割り当てに `mods = 'LEADER'` を指定します。未割り当ての組み合わせは消費され、待ち時間を過ぎた後のキーは通常通り動作します。

Ctrl+Shift+P（`ActivateCommandPalette`）で現在のペインとウィンドウのコマンドを検索できます。検索語を空白で区切ると、すべての語を含む操作が残ります。上下キーで選び Enter または項目のクリックで実行し、Esc で入力中のシェルやエディタに戻ります。項目の右には現在の設定で有効なショートカットを表示します。

Ctrl+Shift+X（`ActivateCopyMode`）でキーボードから履歴を選択できます。矢印または `h j k l` でセル、`b w e` で単語、PageUp / PageDown でページ単位に移動します。`g` は履歴の先頭、Shift+G は末尾です。`v` で文字、Shift+V で行、Ctrl+V で矩形の選択を始めます。移動して範囲を決め、`y` でコピーすると入力へ戻ります。Esc または `q` で取り消せます。

同梱設定では Ctrl+Shift+T（`ShowLauncher`）でランチャーを開きます。既定の選択は「New Window」で、Enter で `default_prog` が新しいウィンドウに起動します。項目の左の文字で直接実行でき、`/` を押すとあいまい検索に切り替わります。上下キーで選択、Esc で元の入力に戻ります。

```lua
config.launch_menu = {
  { label = 'Windows PowerShell', args = { 'powershell.exe', '-NoLogo' } },
  { label = 'Command Prompt', args = { 'cmd.exe', '/d' } },
}
```

各項目は元のウィンドウから独立したシェルを起動します。`cwd` を指定するとそのフォルダーで起動し、相対パスは現在のペインの作業フォルダーから解決します。作業場所はシェルの OSC 7・OSC 9;9 通知、または Nushell などがタイトルに表示するパスを使います。取得できない場合の初期値は laztty の起動フォルダーで、CLI では `--cwd DIRECTORY` で指定できます。`SpawnWindow` と `SpawnCommandInNewWindow { args = {...}, cwd = ... }` はキーにも割り当てられます。

Ctrl+Shift+F（`laztty.action.Search('CurrentSelectionOrEmptyString')`）で端末の出力を検索します。選択範囲があればその文字列を使い、選択がなければこのウィンドウで前回使った検索語と検索方式を呼び出します。Enter・↑・Ctrl+P で古い一致へ、↓・Ctrl+N で新しい一致へ移動します。Ctrl+R で大文字小文字を区別する検索、区別しない検索、大文字を入力したときだけ区別する検索、正規表現を順に切り替えます。Ctrl+U で検索語を消去します。Esc で検索を閉じても結果の位置に留まり、入力を再開するとプロンプトへ戻ります。画面幅で折り返した文字列は元の一行として検索できます。

Ctrl+Shift+K（`laztty.action.ClearScrollback('ScrollbackOnly')`）は現在の画面より古い出力を消去します。現在の画面、入力中のコマンド、シェルのコマンド履歴は保持されます。

同梱プロファイルは `report_unmodified_auxiliary_buttons = false` です。修飾キーなしの中・右クリックは端末アプリへのマウス報告から外れます。中・右ボタンをエディタの操作に使う場合は `true` を指定します。設定を省略した場合の値は `true` です。

既定の割り当ては Ctrl+Shift+C で選択文字列のコピー、Ctrl+Shift+V または Shift+Insert で貼り付け、Shift+PageUp / PageDown でスクロール、Ctrl+Shift+R で再読み込みです。`ScrollByLine(n)` と `ScrollByPage(n)` は負数で履歴側、正数で最新の出力側に移動します。`MinimizeWindow` でウィンドウを最小化し、`DisableDefaultAssignment` でそのキーの組み込み割り当てを外せます。

同梱プロファイルは `CopyOrInterrupt` を Ctrl+C、貼り付けを Ctrl+V、LF を Shift+Enter に割り当てます。`IncreaseFontSize`、`DecreaseFontSize`、`ResetFontSize` は Ctrl+プラス、マイナス、0。`ToggleFullScreen` は Ctrl+Shift+N、`ToggleBackdrop` は Ctrl+Shift+B です。ズームしてもウィンドウの外寸を保ち、シェルと TUI に新しい列数・行数を通知します。

## 再読み込みとイベント

メインの設定ファイルを保存すると、開いているウィンドウにフォント、色、背景、装飾、キー割り当てを反映します。別ファイルとして読み込んだ Lua モジュールだけを編集した場合は Ctrl+Shift+R で再読み込みします。起動済みのシェルと作業内容は維持され、`default_prog` は次に起動するウィンドウに適用されます。実行中に構文エラーや設定値のエラーがあると、従来の設定で動作を続け、末尾の行にエラーを表示します。修正したファイルを保存すると表示が消えます。

`laztty.on('config-loaded', function(config) ... end)` は読み込みのたび、`laztty.on('gui-startup', function(config) ... end)` は起動時のみ実行されます。コールバックは登録順に呼ばれ、引数にはファイルが返した設定テーブルが渡されます。設定値の検証とウィンドウへの適用はコールバックの後に行います。
