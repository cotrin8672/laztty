# はじめての設定

laztty は起動時に `laztty.lua` を読み込みます。キー割り当ては既定で空です。

<div class="grid cards" markdown>

-   **まずは動かす**

    ---

    最小の `laztty.lua` を作成し、`--config-file` で指定して試します。

    [最初の laztty.lua](#first-config)

-   **外観と配色を変える**

    ---

    フォント、Acrylic 背景、透過、カーソル、色、サイドバーとタイトルバーの例を載せています。

    [フォント・背景・カーソル](appearance.md)

-   **キーとイベントを組む**

    ---

    分割・タブ移動・SSH・ユーザー変数・コマンド終了通知のレシピを載せています。

    [キーマップとイベント](keys.md)

-   **仕様を正確に引く**

    ---

    最上位 27 項目・色 12 項目の全表と、全 39 アクションのモード対応を一覧できます。

    [設定項目リファレンス](reference.md) · [アクション・イベント一覧](actions.md)

</div>

## 最初の laztty.lua { #first-config }

既定の配置先は `%USERPROFILE%\.config\laztty\laztty.lua` です（`XDG_CONFIG_HOME` が非空のときは `%XDG_CONFIG_HOME%\laztty\laztty.lua` を参照します）。

```lua
local laztty = require 'laztty'
local config = laztty.config_builder()

config.default_prog = { 'cmd.exe' }
config.font_size = 13

return config
```

`config_builder()` が返すテーブルへ変えたい項目だけ代入し、最後に `return config` で返します。引数付きの起動コマンドは `{ 'pwsh', '-NoLogo' }` のように文字列の配列で書き、先頭に実行ファイル名またはパスを指定します。

別のファイルを試すときは `laztty --config-file .\sample.lua`、設定ファイルと組み込みプロファイルを使わず起動するときは `laztty --no-config` を使います。拡張子は `.lua` のみ読み込みます。エディター補完を入れる手順は [エディター補完](editor.md) にあります。

## 設定ファイルの探索と既定値のちがい { #discovery-defaults }

設定ファイルが**ない**ときは組み込みプロファイルを使いますが、空でも `laztty.lua` を**作成して読み込んだ**ときは、ファイル内で省略した項目に組み込みプロファイルではなく**ファイル内省略値**が使われます。たとえば `font_size` だけを書いた `laztty.lua` を作ると、起動シェルは `%COMSPEC%`、初期サイズは 100×30、背景は不透明に変わります。

```mermaid
flowchart TD
    CLI{"CLI 指定"} -->|"あり"| Opt["CLI 指定に従う"]
    CLI -->|"なし"| Find{"候補ファイル"}
    Find -->|"あり"| User["laztty.lua"]
    Find -->|"なし"| Bundled["組み込み設定"]
```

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

全 27 項目と色 12 項目の正確な既定値・範囲は [設定項目リファレンス](reference.md) を参照してください。

## 設定の反映時期 { #reload }

`laztty` で開いたウィンドウも、`session new`・`session attach`・`session recover` で開いたウィンドウも、起動時と設定ファイルの保存時に設定を読み込みます。複数のウィンドウで同じ端末を使う場合、見た目やキー割り当てはウィンドウごとに変えられます。

**セッションで共有する設定**は、現在接続しているローカルのウィンドウのうち、最初に接続したものから更新できます。そのウィンドウを閉じると、残ったローカル接続のうち最も古いものが引き継ぎます。すべて閉じた場合は、次に `session attach` で開いたローカルのウィンドウで設定を再読み込みすると更新できます。SSH 経由の接続には引き継がれません。

| 設定 | 反映される範囲とタイミング |
| --- | --- |
| フォント・背景効果・枠・サイドバー・点滅間隔・分割線・選択色 | 各ウィンドウの起動時と再読み込み時 |
| `keys`・`key_tables`・`leader`・イベント・`clipboard_read`・`launch_menu`・`webview` | 各ウィンドウの起動時と再読み込み時 |
| 端末の文字色・背景色・ANSI 色・カーソル色・`default_cursor_style` | セッションで共有。再読み込みで既存の端末にも反映 |
| `default_prog`・`color_output`・`kitty_graphics` | セッションで共有。再読み込み後に作るペインから適用 |
| [`program_resume`](reference.md#program-resume) | 通常権限のローカルセッションを作成・復旧するときのみ。既定は無効 |
| `initial_cols`・`initial_rows`・`start_maximized` | ウィンドウの起動時のみ |

再読み込みで設定エラーがあれば画面下端に表示し、修正するまで直前の設定を使います。ファイルを監視できない場合も起動できます。[キーに割り当てた `ReloadConfiguration`](keys.md) で手動で読み直せます。

## クリップボードの読み取り

ペインのプログラムは OSC 52 でクリップボードへ書き込めます。読み取り要求は、そのペインを選択してフォーカスしているウィンドウだけが受け付け、`clipboard_read` で扱いを決めます。

```lua
config.clipboard_read = 'ask' -- 既定。要求ごとにダイアログで確認する
-- config.clipboard_read = 'allow' -- 確認せずに読ませる
-- config.clipboard_read = 'deny' -- 常に拒否する
```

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

ローカルアプリでファイルや共有メモリによる画像転送を使うには、設定ファイルに次を追加します。

```lua
config.kitty_graphics = {
  allow_local_media = true,
  image_storage_mib = 128,
}
```

`allow_local_media` の既定値は `false` です。有効にすると、ローカル PTY のペインからローカルファイルと共有メモリを読み込めます。`--ssh` や SSH 起動アクションで開いたペインには直接転送が適用され、ローカル転送は無効のままになります。ローカルシェルの中から `ssh` を起動すると、その出力もローカルペインの設定で処理されます。

`image_storage_mib` は通常画面と代替画面それぞれの画像保存上限です。1〜256 MiB の整数を指定でき、既定値は `64` です。[共有設定を更新できるウィンドウ](#reload)で再読み込みすると、次に作るペインから適用されます。[各転送媒体の仕様](https://github.com/cotrin8672/laztty/blob/dev/docs/kitty-graphics.md) · [項目仕様を見る](reference.md#graphics-webview)
