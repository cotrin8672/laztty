# 設定項目リファレンス

`laztty.lua` で指定できる最上位の設定項目、色、入れ子テーブル、および Lua 実行環境の制約をまとめています。実用例は [はじめての設定](index.md)、[フォント・背景・カーソル](appearance.md)、[キーマップとイベント](keys.md) を参照してください。アクションとイベント API は [アクション・イベント一覧](actions.md) にあります。

- [Lua 実行環境と検証ルール](#lua-runtime)
- [起動・端末](#launch-terminal) · [フォント・ウィンドウ・背景](#font-window) · [カーソル・色](#cursor-colors) · [サイドバー・タイトルバー](#status-line) · [クリップボード・入力](#clipboard-input) · [キーマップ](#keymaps) · [画像・WebView](#graphics-webview)
- [色の詳細（`colors` 全 12 項目）](#colors-fields)

ファイルがない場合・設定を省略した場合・`--no-config` は同じ既定値を使います。[探索順とコマンドライン指定](index.md#discovery-defaults)

## Lua 実行環境と検証ルール { #lua-runtime }

`laztty.lua` はテキスト形式の Lua チャンクとして読み込まれます（UTF-8 BOM は自動で除去されます。バイトコードは受け付けません）。

| 項目 | 現行仕様 |
| --- | --- |
| モジュール | `require 'laztty'` のみ利用可能（他モジュールや外部ファイルの読み込みは不可） |
| 公開 API | `config_builder()`、`font(family)`、`keymap.set(mode, lhs, rhs, opts?)`、`keymap.del(mode, lhs, opts?)`、`action.*`、`on_user_var_set(name, handler)`、`on_command_finished(handler)` |
| 利用可能な標準グローバル | `assert`、`error`、`ipairs`、`pairs`、`next`、`type`、`tonumber`、`tostring`、`math`、`string`、`table`、`utf8`、`require`（`io`・`os`・`package`・`dofile`・`loadfile` 等は非公開） |
| リソース上限 | メモリ上限 **32 MiB**、設定評価のタイムアウト **500 ms**、イベントハンドラのタイムアウト **10 ms / 回** |
| 厳格な検証 | `config` および各入れ子テーブルで未知のフィールドはエラー。`default_prog` は 1 始まりで欠番のない配列が必要 |

## 起動・端末（6 項目） { #launch-terminal }

共有する色とカーソルは最も古い接続から、既定プログラムと Kitty Graphics はホスト側の最も古いローカル接続から更新できます。[設定の反映時期と引き継ぎ](index.md#reload)を参照してください。

| 項目 | 型・値の範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `default_prog` | `string[]`（先頭は空でない実行ファイル名またはパス） | `{ 'nu' }`、不在時は `%COMSPEC%`（未設定時は `cmd.exe`） | セッションで共有し、新規ペインに適用 |
| [`program_resume`](#program-resume) | `'off'` / `'ask'` / 関数 / 規則テーブル | `'off'` | 通常権限のローカルセッションの作成時・復旧時 |
| `launch_menu` | `LaunchCommand[]`（下の入れ子表を参照） | `{}` | 各ウィンドウの起動・再読み込み時に `show_launcher()` に反映 |
| `color_output` | `'auto'` / `'always'` / `'never'` | `'always'` | セッションで共有し、新規ペインに適用 |
| `initial_cols` | 整数 `2`〜`32767` | `80` | ウィンドウ起動時のみ |
| `initial_rows` | 整数 `1`〜`32767` | `25` | ウィンドウ起動時のみ |

### アプリの再開候補を保存する（`program_resume`） { #program-resume }

既定は `off` です。対応アプリが OSC 7577 で報告した再開候補を保存するには、`laztty.lua` で次のように指定します。

```lua
return {
  program_resume = 'ask',
}
```

文字列の `'ask'` はペインごとに確認し、`'off'`（省略時も同じ）は候補を登録しません。いずれも自動起動を許可する設定ではありません。既存のテーブル形式の設定も使えます。

復旧時に個別の確認が不要な候補を**破棄**するには、文字列の代わりに関数を指定できます。たとえば以下では、指定したネイティブアプリのセッションだけを破棄し、ほかは確認します。

```lua
return {
  program_resume = function(p)
    if p.executable == [[C:\Tools\scratch.exe]] then return 'skip' end
    return 'ask'
  end,
}
```

関数を実行するのは `session recover` を起動したウィンドウだけです。通常終了時の保存から復旧し、検証済みのペインがアクティブになったとき、そのペインにつき1回だけ呼びます。非表示のタブにフォーカスを移しません。関数に渡るのは `executable`、`argv`（引数の配列）、`cwd`、`owner`（`'root'` または `'shell'`）です。受信元を検証できても、申告された引数の実行を承認したことにはなりません。

`'skip'` は再開候補を破棄して通常のシェルに戻します。`'ask'`、エラー、10 ms の時間切れ、それ以外の戻り値は既存の確認画面に進みます。関数から `'auto'` を返しても自動起動はしません。スコープは復旧したウィンドウの寿命までで、他のウィンドウからの attach や設定の再読み込みでは差し替えません。


!!! warning "再開用の引数がディスクに残ります"
    `ask` または `allowlist` にすると、アプリが報告した引数や作業フォルダーがユーザー専用の `%LOCALAPPDATA%\laztty\workspaces\v1\` に保存されます。引数にパスワードや API キーなどを含めるアプリを使う場合は、`off` のままにしてください。

対象は、昇格せずに同じ Windows ログオンで作成したローカル名前付きセッションのローカルペインです。SSH 共有セッション、SSH ペインでは無効です。`laztty`、`laztty -- PROGRAM`、新規ウィンドウ、`session new NAME` は作成時、`session recover NAME` は復旧時の設定を使います。`session attach` や設定の再読み込みでは再開規則は変わりません。

管理者として実行しても設定を変更せずにセッションを作成し、稼働中のセッションに再接続できます。管理者権限ではワークスペースの保存とアプリの再開が無効です。保存済みセッションを一覧表示、復旧、破棄するには、通常権限で `session recover` を実行してください。

通常権限でもサーバーが保存先を開けなかった場合、新しいセッションでは保存とアプリの再開が無効になります。稼働中のセッションには再接続できます。復旧は保存先が利用できるまで停止し、保存済みの候補を残します。

- `ask` で復旧すると、候補のあるペインは保留になります。ペインを左クリックして、実行ファイル、引数、作業フォルダーを確認します。再開を選ぶと一度だけ実行します。キャンセルすると保留のまま残ります。通常シェルを選ぶと候補を破棄します。
- `allowlist` は、Windows の終了通知に応じて正常に保存できた場合に限り、規則に一致した候補を自動で再開します。強制終了後や所有者を確認できない場合は、一致していても確認画面を表示します。
- `off` または設定を省略して復旧すると、保存済みの再開候補は失効し、通常のシェルで開きます。後から `ask` に戻しても、失効した候補は復活しません。

テーブル形式で指定するときだけ `mode` が必須です。文字列では `'off'` と `'ask'` だけを指定できます。未知のモードや項目は設定エラーになります。

PowerShell または Nushell が再開の準備中なら、ペインに待ち時間の上限（20 秒）が表示されます。待っているペインをクリックすると、準備を中止して候補を残せます。手動で再開を選んだときは、そのウィンドウから取り消してください。

PowerShell では補助プロセスの終了を待つために .NET の `Process` を使います。組織のポリシーなどでこの呼び出しが制限されている場合、準備が時間切れになっても候補は残ります。アプリを再開せずに作業を続けるには、再度ペインを選んで通常シェルで開きます。

Neovim 連携が送る `nvim -S <保存ファイル>` のパスは起動ごとに変わります。規則で指定できる引数は固定文字列と UUID だけなので、通常は `allowlist` でも再開の確認が必要です。フォルダー以下の任意のスクリプトを一括で許可する設定はありません。

次の例では、指定のフォルダー以下で、指定の実行ファイルが `resume` とハイフン付き UUID の 2 引数を受け取る場合だけ許可します。引数の順序や個数が異なる場合は確認が必要です。アプリ自体が OSC 7577 に対応している必要があります。

```lua
return {
  program_resume = {
    mode = 'allowlist',
    rules = {
      {
        executable = [[C:\Tools\editor.exe]],
        cwd_under = [[C:\Users\me\work]],
        args = { 'resume', { type = 'uuid' } },
      },
    },
  },
}
```

ファイルが見つからない場合や、アプリが指定した作業フォルダーが消えている場合、再開ボタンは表示されません。通常シェルを選べます。アプリを起動する前に候補を消費するため、途中でサーバーが停止しても同じ候補を自動で繰り返し実行しません。

### `launch_menu` の各要素（`LaunchCommand`）

`SpawnCommandInNewTab`・`SpawnCommandInNewWindow` に渡すテーブルも同じ形式です。

| フィールド | 型 | 必須 | 説明 |
| --- | --- | --- | --- |
| `args` | `string[]` | 必須 | 実行ファイルと引数。先頭要素は空白以外の文字を含む必要がある |
| `cwd` | `string` | 任意 | 起動時の作業フォルダー |
| `label` | `string` | 任意 | ランチャーに表示する名前 |

## フォント・ウィンドウ・背景（9 項目） { #font-window }

実用例は [フォント・背景・カーソル](appearance.md) を参照してください。CLI オプションの `--font`・`--font-size`・`--background`・`--opacity`・`--decorations` が指定された場合は設定ファイルの値より優先します。

| 項目 | 型・値の範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `font` | 空白以外の文字列（`laztty.font('名前')` 可） | `'UDEV Gothic 35NFLG'` | 各ウィンドウの起動・再読み込み時 |
| `font_size` | 数値 `0 < pt <= 256`（ポイント） | `11` | 各ウィンドウの起動・再読み込み時 |
| `font_zoom_factor` | 数値 `1.01`〜`2` | `1.1` | 各ウィンドウの起動・再読み込み時 |
| `synthetic_bold` | 真偽値 | `true` | 各ウィンドウの起動・再読み込み時 |
| `window_decorations` | `'RESIZE'` / <code>'TITLE&#124;RESIZE'</code> | `'RESIZE'` | 各ウィンドウの起動・再読み込み時 |
| `win32_system_backdrop` | `'Acrylic'` / `'Disable'` | `'Acrylic'`、DWM 不可時は不透明へフォールバック | 各ウィンドウの起動・再読み込み時。DWM 非対応環境では不透明表示 |
| `window_background_opacity` | 数値 `0`〜`1` | `Acrylic`: `0`、`Disable`: `1` | 各ウィンドウの起動・再読み込み時。`Acrylic` なしで `1` 未満にすると透過背景になる |
| `backdrop_toggle_opacity` | 数値 `0`〜`1` | `0.7` | 各ウィンドウの起動・再読み込み時。`toggle_backdrop()` で Acrylic から透過へ切り替えたときの不透明度 |
| `start_maximized` | 真偽値 | `true` | ウィンドウ起動時のみ |

## カーソル・色（3 項目） { #cursor-colors }

| 項目 | 型・値の範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `default_cursor_style` | `'BlinkingBlock'` / `'SteadyBlock'` / `'BlinkingBar'` / `'SteadyBar'` / `'BlinkingUnderline'` / `'SteadyUnderline'` | `'BlinkingBlock'` | セッション作成・復旧時と共有設定の再読み込み時 |
| `cursor_blink_rate` | 1 以上の整数（ミリ秒、`0` 不可） | `500` | 各ウィンドウの起動・再読み込み時 |
| `cursor_jump_trail` | 真偽値 | `false` | 各ウィンドウの起動・再読み込み時 |
| `colors` | `Colors` テーブル（下の全 12 項目を参照） | ダーク配色 | 下の `colors` 表を参照 |

### `colors` の全 12 項目 { #colors-fields }

色文字列はすべて `#RRGGBB` 形式（7 文字、16 進数 6 桁）で指定します。

| フィールド | 型 | 既定値 | 適用範囲 |
| --- | --- | --- | --- |
| `foreground` | `#RRGGBB` | `#ffffff` | セッションで共有 |
| `background` | `#RRGGBB` | `#16181a` | セッションで共有 |
| `ansi` | `#RRGGBB` × 8 の配列 | 8 色定義 | セッションで共有 |
| `brights` | `#RRGGBB` × 8 の配列 | 8 色定義 | セッションで共有 |
| `cursor_fg` | `#RRGGBB` | `#16181a` | セッションで共有 |
| `cursor_bg` | `#RRGGBB` | `#ffffff` | セッションで共有 |
| `cursor_border` | `#RRGGBB` | `#ffffff` | セッションで共有 |
| `split` | `#RRGGBB` | `#7b8496` | 各ウィンドウが分割線に使用 |
| `pane_focus_glow` | `#RRGGBB` | `#8edbb4` | 各ウィンドウが Acrylic 光彩に使用 |
| `compose_cursor` | `#RRGGBB` | `#ffbd5e` | 各ウィンドウが Leader 待機・IME 変換中に使用 |
| `selection_fg` | `#RRGGBB` | `#ffffff` | 各ウィンドウが描画に使用 |
| `selection_bg` | `#RRGGBB` | `#3c4048` | 各ウィンドウが描画に使用 |

共有する色は現在最も長く接続しているローカルウィンドウから更新できます。その他の色は各ウィンドウで設定を再読み込みすると反映されます。[設定の反映時期](index.md#reload)

## サイドバー・タイトルバー（1 項目） { #status-line }

タブ一覧は左サイドバーに、ウィンドウボタンは上端ホバー時のタイトルバーに表示されます（下部ステータスバーは廃止）。配色と幅は `status_line` で指定します。

| 項目 | 型・値の範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `status_line` | `StatusLineOptions` テーブル | 下表の既定値 | 各ウィンドウの起動・再読み込み時 |

### `status_line` の入れ子項目（5 項目）

| フィールド | 型・範囲 | 既定値 | 説明 |
| --- | --- | --- | --- |
| `background` | `#RRGGBB` | `#181825` | サイドバーとホバータイトルバーの背景基準色 |
| `surface` | `#RRGGBB` | `#313244` | ウィンドウボタンのホバー背景色 |
| `accent` | `#RRGGBB` | `#89b4fa` | ウィンドウボタンのアクセント色 |
| `tab_max_width` | 整数 `1`〜`65535` | `24` | サイドバーのセル幅（ウィンドウが狭いと縮む）。サイドバー境界のドラッグや `adjust_sidebar_width` で、8 列から端末に 40 列を残す幅までウィンドウごとに一時的に変えられ、設定の再読み込みでこの値に戻る |
| `directory_max_width` | 整数 `1`〜`65535` | `10` | サイドバー内の作業フォルダー表示の最大セル幅 |

## クリップボード・入力（2 項目） { #clipboard-input }

| 項目 | 型・値の範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `clipboard_read` | `'ask'` / `'allow'` / `'deny'` | `'ask'` | 各ウィンドウの起動・再読み込み時。フォーカス中ウィンドウの選択中ペインのみ対象 |
| `report_unmodified_auxiliary_buttons` | 真偽値 | `false` | 各ウィンドウの起動・再読み込み時。マウス報告有効時に修飾なしの左以外ボタンを端末へ送るか制御 |

既定の確認を保つ場合の例です。次の行は設定テーブルを返す前に書きます。

```lua
config.clipboard_read = 'ask' -- 既定。要求ごとにダイアログで確認する
-- config.clipboard_read = 'allow' -- 確認せずに読ませる
-- config.clipboard_read = 'deny' -- 常に拒否する
```

## キーマップ { #keymaps }

キー操作は、設定テーブルのフィールドではなく `require 'laztty'` が提供する API で登録します。

| API | 用途 |
| --- | --- |
| `laztty.keymap.set(mode, lhs, rhs, opts?)` | キー列にアクション・関数・送信用のキー列を割り当てる |
| `laztty.keymap.del(mode, lhs, opts?)` | 同じモードの割り当てを取り除く |
| `laztty.g.mapleader` | `<leader>` に展開するキー（既定はバックスラッシュ）。割り当ての登録より先に設定 |
| `laztty.o.timeoutlen` | キー列が続くのを待つミリ秒数（既定は 1000） |

モード、修飾キー、`desc` と `unique` の使い方は [キーマップとイベント](keys.md) を参照してください。

## 画像・WebView（2 項目） { #graphics-webview }

| 項目 | 型・値の範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `kitty_graphics` | `KittyGraphicsOptions` テーブル | `{ allow_local_media = false, image_storage_mib = 64 }` | セッションで共有し、新規ペインに適用 |
| `webview` | `WebViewConfig` テーブル | `nil` | 各ウィンドウの起動・再読み込み時（`reload_configuration()` で変更なしでも再読み込み） |

### `kitty_graphics` の入れ子項目（2 項目）

| フィールド | 型・範囲 | 既定値 | 説明 |
| --- | --- | --- | --- |
| `allow_local_media` | 真偽値 | `false` | ローカル PTY ペインでのファイル・共有メモリ転送許可。`--ssh` や SSH 起動アクションで開いたペインでは常に無効 |
| `image_storage_mib` | 整数 `1`〜`256` | `64` | 通常画面・代替画面ごとの画像保存上限（MiB） |

ローカルアプリでファイルや共有メモリによる画像転送を使うには、設定ファイルに次を追加します。

```lua
config.kitty_graphics = {
  allow_local_media = true,
  image_storage_mib = 128,
}
```

### `webview` の入れ子項目（5 項目）

| フィールド | 型・範囲 | 必須 | 説明 |
| --- | --- | --- | --- |
| `html` | `string` | 必須 | ローカルの `.html` または `.htm` パス。相対パスは設定ファイルがあるフォルダー基準で解決される |
| `column` | 整数 `0`〜`65535` | 任意 | 配置開始列（0 始まり、既定 `0`） |
| `row` | 整数 `0`〜`65535` | 任意 | 配置開始行（0 始まり、既定 `0`） |
| `columns` | 整数 `1`〜`65535` | 必須 | 表示幅のセル数 |
| `rows` | 整数 `1`〜`65535` | 必須 | 表示高さのセル数 |
