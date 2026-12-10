# はじめての設定

laztty は起動時に `laztty.lua` を読み込みます。キー割り当ては既定で空です。

<div class="grid cards" markdown>

-   **まずは動かす**

    ---

    最小の `laztty.lua` を作成し、`--config-file` で指定して試します。

    [最初の laztty.lua](#first-config)

-   **外観と配色を変える**

    ---

    フォント、Acrylic 背景、透過、カーソル、色、ステータス行の例を載せています。

    [フォント・背景・カーソル](appearance.md)

-   **キーとイベントを組む**

    ---

    分割・タブ移動・SSH・ユーザー変数・コマンド終了通知のレシピを載せています。

    [キーマップとイベント](keys.md)

-   **仕様を正確に引く**

    ---

    最上位 26 項目・色 12 項目の全表と、全 38 アクションのモード対応を一覧できます。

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
    Start["起動時の設定選択"] --> Flag{"CLI オプション"}
    Flag -->|"--no-config"| Empty["空の設定（ファイル内省略値）"]
    Flag -->|"--config-file PATH"| Explicit["指定した .lua を読込"]
    Flag -->|"指定なし"| Xdg{"XDG_CONFIG_HOME が非空か"}
    Xdg -->|"はい"| PathXdg["%XDG_CONFIG_HOME%/laztty/laztty.lua"]
    Xdg -->|"いいえ"| PathUser["%USERPROFILE%/.config/laztty/laztty.lua"]
    PathXdg --> Exists{"ファイルが存在するか"}
    PathUser --> Exists
    Exists -->|"はい"| UserFile["laztty.lua を読込（省略項目はファイル内省略値）"]
    Exists -->|"いいえ"| Bundled["組み込みプロファイル（11 pt・80x25・nu・Acrylic）"]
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
| `show_status_line` | `true` | `false`（2 タブ以上で自動表示） |
| `synthetic_bold` | `true` | `false` |
| `color_output` | `'always'` | `'auto'` |
| `report_unmodified_auxiliary_buttons` | `false` | `true` |
| `colors` | 組み込みダーク配色（`ansi`・`brights` 等） | 端末既定（`pane_focus_glow` は `#8edbb4`） |

全 26 項目と色 12 項目の正確な既定値・範囲は [設定項目リファレンス](reference.md) を参照してください。

## 通常 GUI と名前付きセッションの設定反映時期

通常 GUI は設定ファイルの保存で自動的に再読み込みします。名前付きセッション（`laztty session new` / `attach`）では、端末と起動設定をセッションサーバーが保持し、GUI 側の設定は接続時に読み込みます。

```mermaid
flowchart TD
    subgraph Direct["通常 GUI（laztty）"]
        D1["起動時に laztty.lua を読込"] --> D2["保存または ReloadConfiguration で再読込"]
        D2 --> D3["外観・キー・イベント・色・ステータス行は即反映"]
        D2 --> D4["default_prog・color_output・kitty_graphics は新規ペインから"]
    end
    subgraph Session["名前付きセッション（laztty session）"]
        S1["session new で作成"] --> S2["サーバーが起動・端末配色・初期カーソル・KGP を保持"]
        S3["session attach で接続"] --> S4["GUI が外観・キー・イベント・クリップボードを読込"]
        S4 --> S5["保存時の自動再読込なし（再接続で反映）"]
    end
```

| 設定グループ | 通常 GUI（起動後・保存時再読込） | 名前付きセッション（作成時・接続時） |
| --- | --- | --- |
| フォント・背景・枠・ステータス行・点滅間隔 | 起動時および保存時の再読込で即反映 | `new` / `attach` 時の GUI が適用（保存時再読込なし） |
| `keys`・`key_tables`・`leader`・イベント・`clipboard_read` | 起動時および保存時の再読込で即反映 | `new` / `attach` 時の GUI が適用（再接続で更新） |
| `colors`（`split`・`pane_focus_glow`・`compose_cursor` 等） | 起動時および保存時の再読込で即反映 | `new` / `attach` 時の GUI が描画に使用 |
| `colors`（端末文字/背景/`ansi`/`brights`/カーソル色）・`default_cursor_style` | 起動時および保存時の再読込で反映 | **`session new` 作成時**の値をサーバーが保持 |
| `default_prog`・`color_output`・`kitty_graphics` | 次に開くタブ・ペインから適用 | **`session new` 作成時**の値をサーバーが保持 |
| `initial_cols`・`initial_rows`・`start_maximized` | ウィンドウ起動時のみ | 初期グリッドは `new` 時、ウィンドウ初期寸法・最大化は `new` / `attach` 起動時 |
| `launch_menu`・`webview` | 起動時および再読込で反映 | 名前付きセッションの接続ウィンドウでは未使用 |

通常 GUI で保存時に設定エラーがある場合は画面下端に表示され、修正するまで直前の設定で操作を続けられます。名前付きセッションで未対応の 11 アクションは [アクション・イベント一覧](actions.md) で確認できます。

## クリップボードの読み取り

ペインのプログラムは OSC 52 でクリップボードへ書き込めます。読み取り要求は、そのペインを選択してフォーカスしているウィンドウだけが受け付け、`clipboard_read` で扱いを決めます。名前付きセッションでも、要求したペインを表示している GUI の設定に従います。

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

`image_storage_mib` は通常画面と代替画面それぞれの画像保存上限です。1〜256 MiB の整数を指定でき、既定値は `64` です。通常 GUI では次に作成するペインから適用され、名前付きセッションでは作成時の設定をサーバーが保持します。[各転送媒体の仕様](https://github.com/cotrin8672/laztty/blob/dev/docs/kitty-graphics.md) · [項目仕様を見る](reference.md#graphics-webview)
