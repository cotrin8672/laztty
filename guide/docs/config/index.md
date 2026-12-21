# はじめての設定

シェル・フォント・キー操作は `laztty.lua` で変えられます。まず別ファイルで試すと、普段の設定を上書きせずに見比べられます。

## 最初の laztty.lua { #first-config }

既定の配置先は `%USERPROFILE%\.config\laztty\laztty.lua` です（`XDG_CONFIG_HOME` が非空のときは `%XDG_CONFIG_HOME%\laztty\laztty.lua` を参照します）。

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()

config.default_prog = { 'nu' } -- Nushell がなければ 'cmd.exe' に変更
config.font_size = 13
config.keys = {
  { key = 'F8', action = laztty.action.split_pane { direction = 'right' } },
}

return config
```

1. 上の例を作業フォルダーの `sample.lua` として保存します。
2. PowerShell で `laztty --config-file .\sample.lua` を実行します。新しいウィンドウは指定したシェル・13 ポイントで開きます。
3. F8 を押すと右にペインができます。F8 はこの例で追加した割り当てで、既定のショートカットではありません。
4. 気に入った設定を普段使う設定ファイルへ移します。既存ファイルがあれば、全体を置き換えず、`return config` の前に必要な項目を加えてください。

| 次に変えたいもの | ガイド |
| --- | --- |
| フォント、背景、カーソル | [設定例を見ながら調整する](appearance.md) |
| ショートカット、Leader、イベント | [キーの書き方](keys.md) · [割り当てられるアクション](actions.md) |
| エディターで候補を出す | [LuaLS の型定義を読み込む](editor.md) |
| 既定値・範囲・反映時期 | [設定項目リファレンス](reference.md) · [保存したらいつ効くか](#reload) |

## 設定ファイルの探索と既定値のちがい { #discovery-defaults }

**自分の設定は組み込みプロファイルへの差分ではありません。** ファイルがなければ組み込みプロファイル、読み込めばそのファイルの値を使います。たとえば `return { font_size = 13 }` だけでも、起動シェルは通常 `nu` から `%COMSPEC%` に、初期サイズは 80×25 から 100×30 に変わります。

CLI の `--no-config` と `--config-file` は後勝ちで優先します。`--config-file PATH` で指定した `.lua` ファイルが存在しない場合はエラーになります。どちらも指定しない場合は、`XDG_CONFIG_HOME` が非空なら `%XDG_CONFIG_HOME%\laztty\laztty.lua` だけを候補とし、空または未設定なら `%USERPROFILE%\.config\laztty\laztty.lua` を候補とします。選んだ候補ファイルが見つからない場合に組み込みプロファイルを使います。CLI の `--font`・`--font-size`・`--background`・`--opacity`・`--decorations` は読み込んだ設定の該当項目を上書きします。

| 項目 | 組み込みプロファイル（ファイルなし） | `laztty.lua` 内で省略時 / `--no-config` |
| --- | --- | --- |
| `default_prog` | `{ 'nu' }`（`nu.exe` 不在時は `%COMSPEC%`） | `%COMSPEC%`（未設定時は `cmd.exe`） |
| `font` | `'UDEV Gothic 35NFLG'` | 端末の既定フォント |
| `font_size` | `11` | `12` |
| `initial_cols` / `initial_rows` | `80` / `25` | `100` / `30` |
| `win32_system_backdrop` / `window_background_opacity` | `'Acrylic'` / `0`（DWM 不可時は不透明 `1`） | 指定なし（不透明 `1`） |
| `start_maximized` | `true` | `false` |
| `show_status_line` | `true`（互換用・未使用） | `false`（互換用・未使用） |
| `synthetic_bold` | `true` | `false` |
| `color_output` | `'always'` | `'auto'` |
| `report_unmodified_auxiliary_buttons` | `false` | `true` |
| `colors` | 組み込みダーク配色（`ansi`・`brights` 等） | 端末既定（`pane_focus_glow` は `#8edbb4`） |

その他の設定・色の既定値と範囲は [設定項目リファレンス](reference.md) を参照してください。

## 設定の反映時期 { #reload }

`laztty` で開いたウィンドウも、`session new`・`session attach`・`session recover` で開いたウィンドウも、起動時と設定ファイルの保存時に設定を読み込みます。複数のウィンドウで同じ端末を使う場合、見た目やキー割り当てはウィンドウごとに変えられます。

**セッションで共有する色とカーソルの設定**は、ローカルか SSH かを問わず、現在いちばん長く接続しているウィンドウから更新できます。たとえば先に開いた SSH ウィンドウが残っている間は、後から開いたローカルウィンドウで設定を保存しても、共有パレットは変わりません。先に開いたウィンドウで設定を再読み込みするか、それを閉じてから、残ったウィンドウのうち最も古い接続で再読み込みしてください。

`default_prog` と `kitty_graphics` は接続先の設定です。こちらはホスト側のローカルウィンドウのうち最も古い接続から更新でき、SSH 側からは変更できません。

| 設定 | 反映される範囲とタイミング |
| --- | --- |
| フォント・背景効果・枠・サイドバー・点滅間隔・分割線・選択色 | 各ウィンドウの起動時と再読み込み時 |
| `keys`・`key_tables`・`leader`・イベント・`clipboard_read`・`launch_menu`・`webview` | 各ウィンドウの起動時と再読み込み時 |
| 端末の文字色・背景色・ANSI 色・カーソル色・`default_cursor_style` | セッションで共有。再読み込みで既存の端末にも反映 |
| `color_output` | セッションで共有。最も古い接続での再読み込み後に作るペインから適用 |
| `default_prog`・`kitty_graphics` | セッションで共有。ホスト側の最も古いローカル接続での再読み込み後に作るペインから適用 |
| [`program_resume`](reference.md#program-resume) | 通常権限のローカルセッションを作成・復旧するときのみ。既定は無効 |
| `initial_cols`・`initial_rows`・`start_maximized` | ウィンドウの起動時のみ |

再読み込みで設定エラーがあれば画面下端に表示し、修正するまで直前の設定を使います。ファイルを監視できない場合も起動できます。[キーに割り当てた `ReloadConfiguration`](keys.md) で手動で読み直せます。

## クリップボードの読み取り

ペインのプログラムは OSC 52 でクリップボードへ書き込めます。読み取り要求は、そのペインを選択してフォーカスしているウィンドウだけが受け付け、`clipboard_read` で扱いを決めます。

確認中も画面の更新と出力は止まりません。拒否した要求、確認中に別のペインへ移った要求、ペインやウィンドウを閉じた要求には何も返しません。[項目仕様を見る](reference.md#clipboard-input)

## シェル統合 { #shell-integration }

シェルが作業ディレクトリとコマンドの区間を送ると、laztty は分割時のディレクトリ、出力コピー、プロンプト単位スクロール、コマンドの終了通知に使います。

Nushell では `config.nu` でコマンド区間の通知を有効にします。Windows では作業ディレクトリに `osc9_9`、Unix 系の SSH 先では `osc7` を使います。

```nu
$env.config.shell_integration.osc133 = true
# Windows
$env.config.shell_integration.osc9_9 = true
# Unix 系のホスト
# $env.config.shell_integration.osc7 = true
```

PowerShell では `$PROFILE` のプロンプトに作業ディレクトリと終了コードの通知を追加できます。Bash・Zsh・Fish を SSH 先で使う場合は、接続先のシェル設定に追加します。[Nushell の設定項目](https://www.nushell.sh/book/config_reference.html#terminal-integration) · [PowerShell と Unix 系シェルの設定例](https://learn.microsoft.com/en-us/windows/terminal/tutorials/shell-integration#how-to-enable-shell-integration-marks)

コマンド終了コードでアクションを実行する設定例は [キーマップとイベント（コマンドの終了通知）](keys.md#command-finished) にあります。

## Kitty Graphics

ファイルや共有メモリで画像を受け取る場合だけ、[ローカル転送の設定例](reference.md#graphics-webview)を使ってください。

`allow_local_media` の既定値は `false` です。有効にすると、ローカル PTY のペインからローカルファイルと共有メモリを読み込めます。`--ssh` や SSH 起動アクションで開いたペインには直接転送が適用され、ローカル転送は無効のままになります。ローカルシェルの中から `ssh` を起動すると、その出力もローカルペインの設定で処理されます。

`image_storage_mib` は通常画面と代替画面それぞれの画像保存上限です。1〜256 MiB の整数を指定でき、既定値は `64` です。[共有設定を更新できるウィンドウ](#reload)で再読み込みすると、次に作るペインから適用されます。[各転送媒体の仕様](https://github.com/cotrin8672/laztty/blob/dev/docs/kitty-graphics.md) · [項目仕様を見る](reference.md#graphics-webview)
