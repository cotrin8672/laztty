# TypeScript 設定

laztty は起動時に `%USERPROFILE%\.config\laztty\laztty.ts` を読みます。`XDG_CONFIG_HOME` を設定している環境では、その下の `laztty\laztty.ts` を使います。ファイルがなければ同梱プロファイルが有効になり、最大化した Acrylic のウィンドウで Nushell を開きます。`--config-file` で別の `.ts` ファイルを指定でき、`--no-config` は以下の表にある未指定時の基本値で起動します。設定の実行に必要な JavaScript エンジンは `laztty.exe` に含まれます。[同梱プロファイル](../examples/laztty.ts)

```powershell
cargo run --locked -p laztty -- --config-file examples/laztty.ts
cargo run --locked -p laztty -- --config-file examples/laztty.ts --decorations full -- cmd.exe /d
```

1 行目の例は Nushell、UDEV Gothic 35NFLG 11 pt、タイトルバーなし、背景色の不透明度 0 の Acrylic を指定します。2 行目は同じファイルを読み、装飾と起動コマンドを引数で上書きします。設定項目は CLI 引数、TypeScript ファイル、組み込み値の順で優先されます。

## 設定の書き方

`laztty` をインポートし、設定値は `opt` に代入、キー割り当ては `keymap.set` で登録します。

```typescript
/// <reference path="./laztty.d.ts" />
import { laztty } from 'laztty'
const { opt, action: act, keymap } = laztty

opt.font_size = 11
keymap.set('<C-S-t>', act.spawn_tab())
```

設定例を使う場合は `laztty.ts` と `laztty.d.ts` を同じディレクトリにコピーします。配布版の `laztty.d.ts` は `laztty.exe` の隣にあります。先頭の参照行から型宣言を読み込むと、エディターで設定値、キー割り当て、アクションを補完・型検査できます。[型宣言](../examples/laztty.d.ts)

設定は `import './keys.ts'` のようにローカルファイルへ分割できます。拡張子 `.ts` を含む相対パスで、設定ディレクトリ内のファイルを指定します。相対パスの基準はインポートを書いたファイルの場所です。`laztty.configDir` はメインの設定ファイルの親ディレクトリです。分割した設定を `tsc` で型検査する場合は `--noEmit --allowImportingTsExtensions` を指定できます。

`opt.show_status_line` と `opt.status_line` は、組み込みステータスバーの表示と見た目を設定します。

| フィールド | 値と挙動 |
| --- | --- |
| `default_prog` | 実行ファイル名から始まる文字列の配列。各引数を個別の要素にします。既定は環境変数 `COMSPEC`、未設定なら `cmd.exe`。 |
| `color_output` | 新しい子プロセスに渡す `NO_COLOR` を制御します。既定の `'auto'` は親の `TERM=dumb` のときだけ `NO_COLOR` を取り除き、ほかの環境では親の値を継承します。`'always'` は親の端末にかかわらず `NO_COLOR` を取り除き、`'never'` は `NO_COLOR=1` を渡します。パイプやファイルへの色出力は各 CLI の判定に従います。変更は次の起動時に反映されます。 |
| `font`, `font_size` | `laztty.font('ファミリー名')` または文字列と、0 より大きく 256 以下のポイント数。既定は 12 pt。 |
| `font_zoom_factor` | フォントの拡大・縮小操作 1 回分の倍率。範囲は 1.01〜2.0、既定は 1.1。 |
| `synthetic_bold` | 指定書体に収録された単色の文字では通常字形から太字を合成します。同梱プロファイルで有効です。省略または `false` で太字の書体を選びます。 |
| `window_decorations` | 既定の `'RESIZE'` は枠でサイズ変更、下部ステータスバーの左ドラッグまたは本文の Ctrl+Shift+左ドラッグで移動、Alt+F4 で終了。`'TITLE \| RESIZE'` または `'FULL'` は標準タイトルバーを表示。 |
| `window_background_opacity` | 0.0（透明）〜 1.0（不透明）。既定の背景色に適用し、文字と明示的な ANSI 背景色は不透明に描画。 |
| `win32_system_backdrop` | `'Disable'`（既定）または `'Acrylic'`。Acrylic は Windows 11 ビルド 22621 以降で Windows の透明効果を使用。アクティブな間は背面がぼけ、別ウィンドウへフォーカスを移すと Windows が単色の背景に切り替えることがあります。 |
| `backdrop_toggle_opacity` | `act.toggle_backdrop()` で Acrylic から透過背景へ切り替えた直後の不透明度。範囲は 0〜1、既定は 0.7。 |
| `colors` | `foreground`、`background`、分割線の `split` は `'#RRGGBB'`。標準 8 色を `ansi`、高輝度 8 色を `brights` 配列で個別に設定可能。 |
| `start_maximized` | true で起動時に最大化。同梱プロファイルで有効。 |
| `show_status_line` | 下端にモード、作業フォルダー、プロセスアイコン、接続先などを表示する。同梱プロファイルは有効、未指定は無効。設定を保存すると同じシェルで表示と行数が切り替わる。 |
| `status_line` | `background`、`surface`、`accent` で配色、`tab_max_width` と `directory_max_width` で表示幅を設定します。各項目は個別に省略できます。 |
| `webview` | WebView2 でローカル HTML を端末のセルに重ねて表示します。既定は無効です。[配置の設定](#セルを基準にした-webview-の配置) |
| `initial_cols`, `initial_rows` | 起動時の通常ウィンドウの列数・行数。最大化して起動した場合は最初に最大化を解除したときのサイズになる。同梱プロファイルは 80 列 × 25 行、未指定時は 100 列 × 30 行。 |
| `default_cursor_style`, `cursor_blink_rate` | 点滅の有無と形状を `BlinkingBlock`、`SteadyBlock`、`BlinkingBar`、`SteadyBar`、`BlinkingUnderline`、`SteadyUnderline` から選ぶ。点滅間隔はミリ秒。同梱プロファイルは 500 ms。アプリが指定したカーソル形状も反映。 |

`colors` の `cursor_fg`、`cursor_bg`、`cursor_border`、`compose_cursor` でカーソルを、`selection_fg` と `selection_bg` で選択範囲を配色できます。

`status_line` の色は `'#RRGGBB'` で指定します。既定の `background` は `'#181825'`、`surface` は `'#313244'`、`accent` は `'#89b4fa'` です。`tab_max_width` はタブ 1 個、`directory_max_width` はアクティブなタブの作業フォルダー名の表示幅上限です。既定はそれぞれ 24 セルと 10 セルで、1〜65535 の整数を指定できます。

```typescript
opt.show_status_line = true
opt.status_line = { background: '#16181a', accent: '#5ea1ff', tab_max_width: 28 }
opt.backdrop_toggle_opacity = 0.8
```

## セルを基準にした WebView の配置

`opt.webview` を指定すると、設定を有効にした時点で選択中のペインに WebView を 1 つ配置します。そのペインの左上が原点です。別のペインを選択しても、表示位置は元のペインを基準にします。WebView はペインの見えている範囲に表示されます。

WebView のフォームの入力欄をクリックすると、キーボードで入力でき、Windows の日本語 IME で変換・確定できます。WebView の外側にある端末本文をクリックすると、入力先が端末に戻ります。[入力を試す手順](../README.md#ローカル-html-をグリッドに表示)

```typescript
opt.webview = {
  html: './ui/dist/index.html',
  column: 0,
  row: 0,
  columns: 32,
  rows: 8,
}
```

`column` と `row` は 0〜65535 の整数で、省略時は 0 です。`columns` と `rows` は幅と高さをセル数で指定し、1〜65535 の整数が必要です。`html` にはビルド済みの `.html` または `.htm` のファイルパスを指定します。相対パスの基準はメイン設定ファイルのフォルダーです。

表示には WebView2 Runtime が必要です。Vite を使う場合もビルド出力の `dist/index.html` を指定します。ビルド前に出力先を設定しておけます。HTML の親フォルダー以下の出力が更新されると WebView が再読み込みされます。Ctrl+Shift+R でも再読み込みできます。[サンプル設定](../examples/webview-grid.ts)

シェルから一時的にフォームを開いて送信値を受け取るには `laztty-view` を使います。[フォームを試す手順](../README.md#cli-からフォームを開いて-json-を受け取る)

## キー操作

```typescript
keymap.set('<C-S-c>', act.copy_to('Clipboard'))
keymap.set('<C-S-v>', act.paste_from('Clipboard'))
keymap.set('<S-PageUp>', act.scroll_by_page(-1))
keymap.set('<F8>', act.send_string('git status\r'))
keymap.set('<F9>', act.reload_configuration())
keymap.set('<F11>', act.toggle_maximize_window())
keymap.set('<C-S-w>', act.close_current_tab({ confirm: true }))
```

同梱設定では `const { action: act } = laztty` として、操作を `act.spawn_tab()` のように snake_case で書きます。従来の `laztty.action.SpawnTab()` も使用できます。

修飾キーは `<C-S-t>` のように、キー本体の `t` と Ctrl・Shift を分けて書きます。`A-` は Alt、`Super-` は Windows キーです。従来の `<M-x>` は `<A-x>` の別表記として使えます。同じキーは同じテーブル内で最後の登録が優先されます。使えるキー名は英数字、F1〜F24、Enter、Tab、Esc、Space、Insert、Delete、Home、End、Backspace、PageUp、PageDown、UpArrow、DownArrow、LeftArrow、RightArrow などです。

`<Meta-x>` と `<Hyper-x>` は kitty の独立した修飾キーとして扱います。Windows の通常のキーイベントではこの2種類は生成されません。以前 `<Meta-x>` を Alt+X の意味で使っていた設定は `<A-x>` に変更してください。Windows 自身が予約している Super の組み合わせはアプリに届かない場合があります。

割り当てたショートカットは laztty が処理します。端末に渡すキーは子アプリが要求したモードに応じてエンコードされます。たとえばイベント種別を要求したアプリには、キーを押したときと放したときを区別して送れます。通常のシェルで `<leader>` を設定するためにプロトコルを有効にする必要はありません。[kitty keyboard protocol](https://sw.kovidgoyal.net/kitty/keyboard-protocol/)

`opt.leader` で先頭のキーと待ち時間を設定し、続くキーを `<leader>` に連ねます。同梱設定では Ctrl+Q の後に 1 秒以内に `x` を押すとペインの終了確認が開きます。取り消すと元のシェルで入力を続けられます。未割り当ての組み合わせは消費され、待ち時間を過ぎた後のキーは通常通り動作します。

```typescript
opt.leader = { key: 'q', mods: 'CTRL', timeout_milliseconds: 1000 }
keymap.set('<leader>h', act.split_pane({ direction: 'left' }))
keymap.set('<leader>x', act.close_current_pane({ confirm: true }))
keymap.set('<leader>s', act.activate_key_table({ name: 'resize_mode', one_shot: false }))
keymap.set('h', act.adjust_pane_size('left', 1), { table: 'resize_mode' })
keymap.set('<Esc>', act.pop_key_table(), { table: 'resize_mode' })
```

`{ table: 'resize_mode' }` で登録したキーは、そのキーテーブルが有効な間に使えます。この例では `one_shot: false` を指定しているため、Esc でテーブルを閉じるまで `h` を繰り返し使えます。

WebView2 にフォーカスがある間も、laztty のキーバインドとリーダーを使えます。端末に入力先を戻す操作は、リーダーを設定した場合は `<leader>u`、設定していない場合は Ctrl+Shift+U です。`keymap.set` の `act.release_webview_focus()` で割り当てを変更できます。

Ctrl+Shift+P（`act.activate_command_palette`）で現在のペインとウィンドウのコマンドを検索できます。検索語を空白で区切ると、すべての語を含む操作が残ります。上下キーで選び Enter または項目のクリックで実行し、Esc で入力中のシェルやエディタに戻ります。項目の右には現在の設定で有効なショートカットを表示します。

Ctrl+Shift+X（`act.activate_copy_mode`）でキーボードから履歴を選択できます。矢印または `h j k l` でセル、`b w e` で単語、PageUp / PageDown でページ単位に移動します。`g` は履歴の先頭、Shift+G は末尾です。`v` で文字、Shift+V で行、Ctrl+V で矩形の選択を始めます。移動して範囲を決め、`y` でコピーすると入力へ戻ります。Esc または `q` で取り消せます。

Ctrl+Shift+T で同じウィンドウに新しいタブが開き、選択中のペインの作業フォルダーで `default_prog` が起動します。

| 操作 | 同梱設定のキー |
| --- | --- |
| 次のタブ・前のタブへ移る | Ctrl+Tab・Ctrl+Shift+Tab |
| 前のタブ・次のタブへ移る | Ctrl+PageUp・Ctrl+PageDown |
| 1〜8 番目・最後のタブへ移る | Ctrl+Shift+1〜8・Ctrl+Shift+9 |
| 左・下・上・右に分割する | Ctrl+Q の後に `h`・`j`・`k`・`l` |
| 隣のペインへ移る | Alt を押しながら `h`・`j`・`k`・`l` |
| 分割境界を動かす | Ctrl+Q の後に `s`、続けて `h`・`j`・`k`・`l`。Enter または Esc で終了 |
| ペインを閉じる | Ctrl+Q の後に `x` |
| タブを閉じる | Ctrl+Shift+W |

コピーモードでは `f`・`F` の次に文字を入力してその文字へ移動できます。`t`・`T` は手前で止まり、`;` で繰り返し、`,` で逆方向に検索します。選択中の `o` は反対側の端に移り、矩形選択中の `O` は左右の端を入れ替えます。

起動するシェルを一覧から選びたい場合は、任意のキーに `act.show_launcher()` を割り当てます。項目の左の文字で直接実行でき、`/` で検索、上下キーで選択、Esc で元の入力に戻ります。

```typescript
keymap.set('<F7>', act.show_launcher())
opt.launch_menu = [
  { label: 'Windows PowerShell', args: ['powershell.exe', '-NoLogo'] },
  { label: 'Command Prompt', args: ['cmd.exe', '/d'] },
]
```

各項目は元のウィンドウから独立したシェルを起動します。`cwd` を指定するとそのフォルダーで起動し、相対パスは現在のペインの作業フォルダーから解決します。作業場所はシェルの OSC 7・OSC 9;9 通知、または Nushell などがタイトルに表示するパスを使います。取得できない場合の初期値は laztty の起動フォルダーで、CLI では `--cwd DIRECTORY` で指定できます。`act.spawn_window()` と `act.spawn_command_in_new_window({ args: ['cmd.exe', '/d'], cwd: '.' })` はキーにも割り当てられます。同じウィンドウで開く場合は `act.spawn_command_in_new_tab({ args: ['cmd.exe', '/d'] })` を使います。

Ctrl+Shift+F（`laztty.action.search('CurrentSelectionOrEmptyString')`）で端末の出力を検索します。選択範囲があればその文字列を使い、選択がなければこのウィンドウで前回使った検索語と検索方式を呼び出します。Enter・↑・Ctrl+P で古い一致へ、↓・Ctrl+N で新しい一致へ移動します。Ctrl+R で大文字小文字を区別する検索、区別しない検索、大文字を入力したときだけ区別する検索、正規表現を順に切り替えます。Ctrl+U で検索語を消去します。Esc で検索を閉じても結果の位置に留まり、入力を再開するとプロンプトへ戻ります。画面幅で折り返した文字列は元の一行として検索できます。

Ctrl+Shift+K（`laztty.action.clear_scrollback('ScrollbackOnly')`）は現在の画面より古い出力を消去します。現在の画面、入力中のコマンド、シェルのコマンド履歴は保持されます。

同梱プロファイルは `opt.report_unmodified_auxiliary_buttons = false` です。修飾キーなしの中・右クリックは端末アプリへのマウス報告から外れます。中・右ボタンをエディタの操作に使う場合は `true` を指定します。設定を省略した場合の値は `true` です。

SGR ピクセルモード（DEC 1016）では、Ghostty の規約に従い、端末ペインの左上を `(0, 0)` とした Windows の物理ピクセル座標を報告します。画面やセルのピクセル寸法への問い合わせには、現在の描画サイズを返します。

既定の割り当ては Ctrl+Shift+C で選択文字列のコピー、Ctrl+Shift+V または Shift+Insert で貼り付け、Shift+PageUp / PageDown でスクロール、Ctrl+Shift+R で再読み込みです。`act.scroll_by_line(n)` と `act.scroll_by_page(n)` は負数で履歴側、正数で最新の出力側に移動します。`act.minimize_window()` でウィンドウを最小化し、`keymap.set('<C-S-c>', act.disable_default_assignment())` で組み込みのコピー割り当てを外せます。

同梱プロファイルは `act.copy_or_interrupt` を Ctrl+C、貼り付けを Ctrl+V、LF を Shift+Enter に割り当てます。`act.increase_font_size`、`act.decrease_font_size`、`act.reset_font_size` は Ctrl+プラス、マイナス、0。`act.toggle_full_screen` は Ctrl+Shift+N、`act.toggle_backdrop` は Ctrl+Shift+B です。ズームしてもウィンドウの外寸を保ち、シェルと TUI に新しい列数・行数を通知します。

OSC 133 を出すシェルでは、`act.scroll_by_prompt(-1)` が前のプロンプト、`act.scroll_by_prompt(1)` が次のプロンプトへの移動です。既定は Ctrl+Shift+PageUp / PageDown です。出力範囲を Ctrl+Alt+左クリックすると、プロンプトと入力を除いたコマンド出力をコピーします。アプリがマウス報告を要求している間はアプリの操作が優先されます。

## ペイン変数（OSC 1337）

CLI は `OSC 1337;SetUserVar=名前=Base64値` で、ペインに UTF-8 の文字列を設定できます。終端は BEL または ST です。たとえば PowerShell で次を実行すると、現在のペインの `PROJECT` が `laztty` になります。

```powershell
[Console]::Write("$([char]27)]1337;SetUserVar=PROJECT=bGF6dHR5$([char]7)")
```

```typescript
import { laztty } from 'laztty'

laztty.formatPaneTitle((vars, title) => vars.PROJECT || title)
```

各 GUI はアクティブペインを最初に表示するときと、変数または端末タイトルが変わったときにタイトルを評価します。`laztty.on('user-var-changed', (paneId, name, value, vars) => { ... })` はタイトル評価の前に呼ばれます。ペインに切り替えたときや再 attach 時には現在値が渡されます。同じ描画の前に値を複数回更新した場合、GUI が受け取るのは最新値です。変数はセッションサーバーのペインに保持されます。

上限はペインあたり64変数、名前は UTF-8 で128バイト、値は復号後4096バイトです。空の値は空文字列として保持します。不正な Base64、UTF-8、上限を超えた設定は直前の値を保ちます。

## 再読み込みとイベント

メインの設定ファイルや読み込み済みのローカルモジュールを保存すると、開いているウィンドウにフォント、色、背景、装飾、キー割り当てを反映します。Ctrl+Shift+R で手動でも再読み込みできます。起動済みのシェルと作業内容は維持され、`default_prog` は次に起動するシェルに適用されます。実行中に構文エラーや設定値のエラーがあると、従来の設定で動作を続け、末尾の行にエラーを表示します。再読み込みに成功するとエラー表示が消えます。

`laztty.on('config-loaded', ...)` は読み込みのたびに実行されます。起動時は続けて `laztty.on('gui-startup', ...)` のコールバックも実行されます。各イベントのコールバックは登録順に同期的に呼ばれ、引数は `laztty.opt` と同じ設定オブジェクトです。設定値の検証とウィンドウへの適用はコールバックの後に行います。

```typescript
laztty.on('config-loaded', (options) => {
  options.font_size ??= 11
})

laztty.on('gui-startup', (options) => {
  options.start_maximized = true
})
```
