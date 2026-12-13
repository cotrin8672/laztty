# 設定項目リファレンス

`laztty.lua` で指定できる最上位 **27 項目**、色 **12 項目**、実装済みの入れ子テーブル、および Lua 実行環境の制約をまとめています。実用例は [はじめての設定](index.md)、[フォント・背景・カーソル](appearance.md)、[キーマップとイベント](keys.md) を参照してください。アクションとイベント API は [アクション・イベント一覧](actions.md) にあります。

- [Lua 実行環境と検証ルール](#lua-runtime)
- [起動・端末](#launch-terminal) · [フォント・ウィンドウ・背景](#font-window) · [カーソル・色](#cursor-colors) · [サイドバー・タイトルバー](#status-line) · [クリップボード・入力](#clipboard-input) · [キーマップ](#keymaps) · [画像・WebView](#graphics-webview)
- [色の詳細（`colors` 全 12 項目）](#colors-fields)

!!! note "既定値の見方"
    表の「ファイル内省略時」は、`laztty.lua` が読み込まれたときに該当項目を省略した場合（または `--no-config` 起動時）の値です。設定ファイル自体が存在しないときの組み込みプロファイルとの違いは [設定ファイルの探索と既定値のちがい](index.md#discovery-defaults) で比較できます。

## Lua 実行環境と検証ルール { #lua-runtime }

`laztty.lua` はテキスト形式の Lua チャンクとして読み込まれます（UTF-8 BOM は自動で除去されます。バイトコードは受け付けません）。

| 項目 | 現行仕様 |
| --- | --- |
| モジュール | `require 'laztty'` のみ利用可能（他モジュールや外部ファイルの読み込みは不可） |
| 公開 API | `config_builder()`、`font(family)`、`keymap.set(lhs, action, options?)`、`action.*`、`on_user_var_set(name, handler)`、`on_command_finished(handler)` |
| 利用可能な標準グローバル | `assert`、`error`、`ipairs`、`pairs`、`next`、`type`、`tonumber`、`tostring`、`math`、`string`、`table`、`utf8`、`require`（`io`・`os`・`package`・`dofile`・`loadfile` 等は非公開） |
| リソース上限 | メモリ上限 **32 MiB**、設定評価のタイムアウト **500 ms**、イベントハンドラのタイムアウト **10 ms / 回** |
| 厳格な検証 | `config` および各入れ子テーブルで未知のフィールドはエラー。`default_prog` と `keys` は 1 始まりで欠番のない配列が必要 |

## 起動・端末（6 項目） { #launch-terminal }

| 項目 | 型・値の範囲 | ファイル内省略時（組み込みプロファイル） | 反映時期（通常 GUI / 名前付きセッション） |
| --- | --- | --- | --- |
| `default_prog` | `string[]`（先頭は空でない実行ファイル名またはパス） | `%COMSPEC%` または `cmd.exe`（組み込み: `{ 'nu' }`、不在時は `%COMSPEC%`） | 通常: 新規タブ・ペイン・ウィンドウから / セッション: `session new` 作成時にサーバーが保持 |
| [`program_resume`](#program-resume) | `{ mode = 'off' }` または `{ mode = 'ask' }` | `{ mode = 'off' }`（組み込みも同じ） | ローカルの名前付きセッションの作成時・復旧時 |
| `launch_menu` | `LaunchCommand[]`（下の入れ子表を参照） | `{}`（組み込み: `{}`） | 通常: 起動・再読込で `ShowLauncher` に反映 / セッション: `ShowLauncher` 未対応のため未使用 |
| `color_output` | `'auto'` / `'always'` / `'never'` | `'auto'`（組み込み: `'always'`） | 通常: 新規ペインから / セッション: `session new` 作成時にサーバーが保持 |
| `initial_cols` | 整数 `2`〜`32767` | `100`（組み込み: `80`） | 通常: ウィンドウ起動時のみ / セッション: 初期グリッドは `new` 時、ウィンドウ初期幅は `new` / `attach` 時 |
| `initial_rows` | 整数 `1`〜`32767` | `30`（組み込み: `25`） | 通常: ウィンドウ起動時のみ / セッション: 初期グリッドは `new` 時、ウィンドウ初期高さは `new` / `attach` 時 |

### アプリの再開候補を保存する（`program_resume`） { #program-resume }

既定は `off` です。対応アプリが OSC 7577 で報告した再開候補を保存するには、`laztty.lua` で次のように指定します。

```lua
return {
  program_resume = { mode = 'ask' },
}
```

!!! warning "再開用の引数がディスクに残ります"
    `ask` にすると、アプリが報告した引数や作業フォルダーがユーザー専用の `%LOCALAPPDATA%\laztty\workspaces\v1\` に保存されます。引数にパスワードや API キーなどを含めるアプリを使う場合は、`off` のままにしてください。

対象は、昇格せずに同じ Windows ログオンで作成したローカル名前付きセッションのローカルペインです。通常のウィンドウ、SSH 共有セッション、SSH ペインでは無効です。`session new` と `session recover NAME` はそれぞれ実行時の設定を読み込みます。`session attach` で稼働中の設定は変わりません。

管理者として実行しても設定を変更せずにセッションを作成し、稼働中のセッションに再接続できます。管理者権限ではワークスペースの保存とアプリの再開が無効です。保存済みセッションを一覧表示、復旧、破棄するには、通常権限で `session recover` を実行してください。

- `ask` で復旧すると、候補のあるペインは保留になります。現在はアプリの再起動が無効です。保留のままにするか、通常のシェルで開けます。
- `off` または設定を省略して復旧すると、保存済みの再開候補は失効し、通常のシェルで開きます。後から `ask` に戻しても、失効した候補は復活しません。

`program_resume` を指定した場合は `mode` が必須です。`ask` と `off` 以外の値や未知の項目は設定エラーになります。

### `launch_menu` の各要素（`LaunchCommand`）

`SpawnCommandInNewTab`・`SpawnCommandInNewWindow` に渡すテーブルも同じ形式です。

| フィールド | 型 | 必須 | 説明 |
| --- | --- | --- | --- |
| `args` | `string[]` | 必須 | 実行ファイルと引数。先頭要素は空白以外の文字を含む必要がある |
| `cwd` | `string` | 任意 | 起動時の作業フォルダー |
| `label` | `string` | 任意 | ランチャーに表示する名前 |

## フォント・ウィンドウ・背景（9 項目） { #font-window }

実用例は [フォント・背景・カーソル](appearance.md) を参照してください。CLI オプションの `--font`・`--font-size`・`--background`・`--opacity`・`--decorations` が指定された場合は設定ファイルの値より優先します。

| 項目 | 型・値の範囲 | ファイル内省略時（組み込みプロファイル） | 反映時期（通常 GUI / 名前付きセッション） |
| --- | --- | --- | --- |
| `font` | 空白以外の文字列（`laztty.font('名前')` 可） | 端末既定フォント（組み込み: `'UDEV Gothic 35NFLG'`） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI |
| `font_size` | 数値 `0 < pt <= 256`（ポイント） | `12`（組み込み: `11`） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI |
| `font_zoom_factor` | 数値 `1.01`〜`2` | `1.1`（組み込み: `1.1`） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI |
| `synthetic_bold` | 真偽値 | `false`（組み込み: `true`） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI |
| `window_decorations` | `'RESIZE'` / <code>'TITLE &#124; RESIZE'</code>（別名 <code>'TITLE&#124;RESIZE'</code>, `'FULL'`） | `'RESIZE'` 相当（組み込み: `'RESIZE'`） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI |
| `win32_system_backdrop` | `'Acrylic'` / `'Disable'` | 指定なし（組み込み: `'Acrylic'`、DWM 不可時は不透明へフォールバック） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI。明示的な `'Acrylic'` は DWM 非対応環境でエラー |
| `window_background_opacity` | 数値 `0`〜`1` | `Acrylic` 時は `0.55`、通常は `1`（組み込み: `0`） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI。`Acrylic` なしで `1` 未満にすると透過背景になる |
| `backdrop_toggle_opacity` | 数値 `0`〜`1` | `0.7`（組み込み: `0.7`） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI。`ToggleBackdrop` で Acrylic から透過へ切り替えたときの不透明度 |
| `start_maximized` | 真偽値 | `false`（組み込み: `true`） | 通常: ウィンドウ起動時のみ / セッション: `new`・`attach` のウィンドウ起動時のみ |

## カーソル・色（3 項目） { #cursor-colors }

| 項目 | 型・値の範囲 | ファイル内省略時（組み込みプロファイル） | 反映時期（通常 GUI / 名前付きセッション） |
| --- | --- | --- | --- |
| `default_cursor_style` | `'BlinkingBlock'` / `'SteadyBlock'` / `'BlinkingBar'` / `'SteadyBar'` / `'BlinkingUnderline'` / `'SteadyUnderline'` | `'BlinkingBlock'`（組み込み: `'BlinkingBlock'`） | 通常: 起動・再読込 / セッション: `session new` 作成時にサーバーが保持 |
| `cursor_blink_rate` | 1 以上の整数（ミリ秒、`0` 不可） | `500`（組み込み: `500`） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI |
| `colors` | `Colors` テーブル（下の全 12 項目を参照） | 各項目未設定（組み込み: ダーク配色） | 下の `colors` 表を参照 |

### `colors` の全 12 項目 { #colors-fields }

色文字列はすべて `#RRGGBB` 形式（7 文字、16 進数 6 桁）で指定します。

| フィールド | 型 | ファイル内省略時（組み込みプロファイル） | 名前付きセッションでの扱い |
| --- | --- | --- | --- |
| `foreground` | `#RRGGBB` | 端末既定（組み込み: `#ffffff`） | `session new` 作成時にサーバーが保持 |
| `background` | `#RRGGBB` | 端末既定（組み込み: `#16181a`） | `session new` 作成時にサーバーが保持 |
| `ansi` | `#RRGGBB` × 8 の配列 | 端末既定（組み込み: 8 色定義） | `session new` 作成時にサーバーが保持 |
| `brights` | `#RRGGBB` × 8 の配列 | 端末既定（組み込み: 8 色定義） | `session new` 作成時にサーバーが保持 |
| `cursor_fg` | `#RRGGBB` | 端末既定（組み込み: `#16181a`） | `session new` 作成時にサーバーが保持 |
| `cursor_bg` | `#RRGGBB` | 端末既定（組み込み: `#ffffff`） | `session new` 作成時にサーバーが保持 |
| `cursor_border` | `#RRGGBB` | 端末既定（組み込み: `#ffffff`） | `session new` 作成時にサーバーが保持 |
| `split` | `#RRGGBB` | 既定色（組み込み: `#7b8496`） | `new`・`attach` 時の GUI が分割線に使用 |
| `pane_focus_glow` | `#RRGGBB` | `#8edbb4`（組み込み: `#8edbb4`） | `new`・`attach` 時の GUI が Acrylic 光彩に使用 |
| `compose_cursor` | `#RRGGBB` | 未設定（組み込み: `#ffbd5e`） | `new`・`attach` 時の GUI が Leader 待機・IME 変換中に使用 |
| `selection_fg` | `#RRGGBB` | 背景色反転（組み込み: `#ffffff`） | `new`・`attach` 時の GUI が描画に使用 |
| `selection_bg` | `#RRGGBB` | 文字色反転（組み込み: `#3c4048`） | `new`・`attach` 時の GUI が描画に使用 |

通常 GUI では 12 項目すべて起動時および再読み込み時に反映されます。

## サイドバー・タイトルバー（2 項目） { #status-line }

タブ一覧は左サイドバーに、ウィンドウボタンは上端ホバー時のタイトルバーに表示されます（下部ステータスバーは廃止）。設定キーは互換性のため `status_line`・`show_status_line` のままです。

| 項目 | 型・値の範囲 | ファイル内省略時（組み込みプロファイル） | 反映時期（通常 GUI / 名前付きセッション） |
| --- | --- | --- | --- |
| `show_status_line` | 真偽値 | `false`（組み込み: `true`）。互換用に受理されるが現在の描画では未使用 | 互換用（描画には反映されない） |
| `status_line` | `StatusLineOptions` テーブル | 下表の既定値（組み込みも同じ） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI |

### `status_line` の入れ子項目（5 項目）

| フィールド | 型・範囲 | 既定値 | 説明 |
| --- | --- | --- | --- |
| `background` | `#RRGGBB` | `#181825` | サイドバーとホバータイトルバーの背景基準色 |
| `surface` | `#RRGGBB` | `#313244` | ウィンドウボタンのホバー背景色 |
| `accent` | `#RRGGBB` | `#89b4fa` | ウィンドウボタンのアクセント色 |
| `tab_max_width` | 整数 `1`〜`65535` | `24` | サイドバーのセル幅（ウィンドウが狭いと縮む）。サイドバー境界のドラッグや `adjust_sidebar_width` で、8 列から端末に 40 列を残す幅までウィンドウごとに一時的に変えられ、設定の再読み込みでこの値に戻る |
| `directory_max_width` | 整数 `1`〜`65535` | `10` | サイドバー内の作業フォルダー表示の最大セル幅 |

## クリップボード・入力（2 項目） { #clipboard-input }

| 項目 | 型・値の範囲 | ファイル内省略時（組み込みプロファイル） | 反映時期（通常 GUI / 名前付きセッション） |
| --- | --- | --- | --- |
| `clipboard_read` | `'ask'` / `'allow'` / `'deny'` | `'ask'`（組み込み: `'ask'`） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI。フォーカス中ウィンドウの選択中ペインのみ対象 |
| `report_unmodified_auxiliary_buttons` | 真偽値 | `true`（組み込み: `false`） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI。マウス報告有効時に修飾なしの左以外ボタンを端末へ送るか制御 |

## キーマップ（3 項目） { #keymaps }

書き方と修飾キー・キー名の詳細は [キーマップとイベント](keys.md) を参照してください。

| 項目 | 型・値の範囲 | ファイル内省略時（組み込みプロファイル） | 反映時期（通常 GUI / 名前付きセッション） |
| --- | --- | --- | --- |
| `keys` | `KeyBinding[]`（欠番なし配列） | `{}`（組み込み: `{}`） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI |
| `key_tables` | `table<string, KeyBinding[]>`（テーブル名は空白不可） | `{}`（組み込み: `{}`） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI |
| `leader` | `Leader` テーブル | `nil`（組み込み: `nil`） | 通常: 起動・再読込 / セッション: `new`・`attach` 時の GUI |

### `keys` / `key_tables` の各要素（`KeyBinding`）と `leader`

| 対象 | フィールド | 型 | 必須 | 説明 |
| --- | --- | --- | --- | --- |
| `KeyBinding` | `key` | `string` | 必須 | キー名（英数字、F1〜F24、`Enter`・`Space`・矢印・`+`・`=`・`-` 等） |
| `KeyBinding` | `mods` | `string` | 任意 | `CTRL`・`SHIFT`・`ALT`（`M`）・`SUPER`（`WIN`）・`LEADER` を <code>&#124;</code> 区切り。`key_tables` 内では `LEADER` 不可。`HYPER`・`META` は受理されるが現行 GUI 入力で発火しない |
| `KeyBinding` | `action` | `laztty.Action` または関数 | 必須 | `laztty.action.*` で作成したアクション。関数は[キーに関数を割り当てる](keys.md#key-functions)を参照 |
| `leader` | `key` | `string` | 必須 | Leader 前置キー名 |
| `leader` | `mods` | `string` | 任意 | 修飾キー（`LEADER` 不可、`HYPER`・`META` は現行 GUI 入力で発火しない） |
| `leader` | `timeout_milliseconds` | 整数（`u32`） | 任意 | 待機時間（ミリ秒、省略時は `1000`） |

## 画像・WebView（2 項目） { #graphics-webview }

| 項目 | 型・値の範囲 | ファイル内省略時（組み込みプロファイル） | 反映時期（通常 GUI / 名前付きセッション） |
| --- | --- | --- | --- |
| `kitty_graphics` | `KittyGraphicsOptions` テーブル | `{ allow_local_media = false, image_storage_mib = 64 }` | 通常: 新規ペインから / セッション: `session new` 作成時にサーバーが保持 |
| `webview` | `WebViewConfig` テーブル | `nil`（組み込み: `nil`） | 通常: 起動・再読込（`ReloadConfiguration` で変更なしでも再読込） / セッション: 接続ウィンドウでは未使用 |

### `kitty_graphics` の入れ子項目（2 項目）

| フィールド | 型・範囲 | 既定値 | 説明 |
| --- | --- | --- | --- |
| `allow_local_media` | 真偽値 | `false` | ローカル PTY ペインでのファイル・共有メモリ転送許可。`--ssh` や SSH 起動アクションで開いたペインでは常に無効 |
| `image_storage_mib` | 整数 `1`〜`256` | `64` | 通常画面・代替画面ごとの画像保存上限（MiB） |

### `webview` の入れ子項目（5 項目）

| フィールド | 型・範囲 | 必須 | 説明 |
| --- | --- | --- | --- |
| `html` | `string` | 必須 | ローカルの `.html` または `.htm` パス。相対パスは設定ファイルがあるフォルダー基準で解決される |
| `column` | 整数 `0`〜`65535` | 任意 | 配置開始列（0 始まり、既定 `0`） |
| `row` | 整数 `0`〜`65535` | 任意 | 配置開始行（0 始まり、既定 `0`） |
| `columns` | 整数 `1`〜`65535` | 必須 | 表示幅のセル数 |
| `rows` | 整数 `1`〜`65535` | 必須 | 表示高さのセル数 |
