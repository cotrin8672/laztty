# アクション・イベント一覧

`laztty.action` が提供する全 **38 アクション** を用途別に引けます。キー割り当ての書き方と実用例は [キーマップとイベント](keys.md)、設定項目全体は [設定項目リファレンス](reference.md) を参照してください。

- [起動・ランチャー（7 種）](#launch) · [ペイン・タブ操作（8 種）](#panes-tabs) · [スクロール・履歴・検索（5 種）](#scroll-search)
- [コピー・貼り付け・送信（5 種）](#clipboard-send) · [キーテーブル・パレット・設定（4 種）](#keys-config) · [外観・ウィンドウ・フォーカス（9 種）](#appearance-window)
- [イベント API（2 種）とペイン選択・登録の契約](#events)

**設定の破壊的変更:** 以前の設定で `act.copy_to('Clipboard')` のように固定文字列を渡していた場合は、`act.copy_to()` のように引数を削除してください。`search()`、`clear_scrollback()`、`paste_from()` も同様です。検索・消去・コピー・貼り付けの動作は変わりません。

## 呼び出し方

- 全 38 種を **snake_case** の関数で呼び出します（例: `act.spawn_tab()`、`act.set_cursor_color('#9ad794')`）。laztty の他の Lua API と同じ命名です。
- 引数がないアクションも `act.spawn_tab()` のように呼び出し、その戻り値を渡します。
- キーにはアクションの代わりに関数も割り当てられます。契約は[キーに割り当てた関数](#key-functions)を参照してください。
- 新しいタブや分割ペインは現在のセッションに加わります。新しいウィンドウを開くアクションは、自動で名前を付けた別のローカルセッションを作ります。

## 起動・ランチャー（7 種） { #launch }

| アクション | 引数・範囲 | 動作 |
| --- | --- | --- |
| `show_launcher()` | なし | `launch_menu` と起動操作を選ぶランチャーを開く |
| `spawn_tab()` | なし | 既定シェルで新しいタブを開く |
| `spawn_command_in_new_tab(cmd)` | `{ args = string[], cwd? = string, label? = string }`（`args[1]` は空白以外の文字列） | 指定コマンドで新しいタブを開く。`cwd` が UTF-8 で表せない場合は通知して中断 |
| `spawn_ssh_in_new_tab(profile)` | `{ host = string }`（`~/.ssh/config` の Host 名。英数字・`.`・`_`・`-`、先頭 `-` 不可） | 指定 SSH プロファイルで新しいタブを開く（[実例](keys.md#ssh-profiles)） |
| `spawn_window()` | なし | 既定シェルで新しいウィンドウを開く（起動時のウィンドウ系 CLI 引数を引き継ぐ） |
| `spawn_command_in_new_window(cmd)` | `{ args = string[], cwd? = string, label? = string }` | 指定コマンドで新しいウィンドウを開く |
| `spawn_ssh_in_new_window(profile)` | `{ host = string }` | 指定 SSH プロファイルで新しいウィンドウを開く |

## ペイン・タブ操作（8 種） { #panes-tabs }

方向指定（`direction`）は `'Left'` / `'Right'` / `'Up'` / `'Down'` で、大文字小文字を区別しません。

| アクション | 引数・範囲 | 動作 |
| --- | --- | --- |
| `split_pane(opts)` | `{ direction = Direction }` | 現在のペインを分割（SSH ペインでは同じ接続先の新しい SSH シェルを開く） |
| `activate_pane_direction(dir)` | `Direction` | 指定方向の隣接ペインへフォーカスを移す |
| `adjust_pane_size(dir, cells)` または `adjust_pane_size({ dir, cells })` | `Direction`, 整数 `cells`（`1`〜`65535`） | アクティブな分割境界をセル単位で調整する |
| `adjust_sidebar_width(columns)` | 0 以外の整数 `columns`（`-32768`〜`32767`、正で広げる） | このウィンドウのタブサイドバーの幅を列単位で変える。サイドバー境界のドラッグと同じく、サイドバーの最小幅と端末の最小列数で制限される。設定ファイルは書き換えず、設定の再読み込みで `status_line.tab_max_width` の幅に戻る |
| `activate_tab_relative(offset)` | 整数 `offset`（`i32`、例: `-1`, `1`） | 現在のタブから相対移動する |
| `activate_tab(index)` | 整数 `index`（`0` 始まり、負数は末尾基準） | 指定番号のタブを選択する。正の範囲外は無視し、タブ数を超える負数は先頭タブ `0` に丸める |
| `close_current_pane(opts)` | `{ confirm = boolean }`（必須） | 現在のペインを閉じる。`confirm = true` で確認ダイアログを表示 |
| `close_current_tab(opts)` | `{ confirm = boolean }`（必須） | 現在のタブを閉じる。`confirm = true` で確認ダイアログを表示 |

## スクロール・履歴・検索（5 種） { #scroll-search }

| アクション | 引数・範囲 | 動作 |
| --- | --- | --- |
| `search()` | なし | 選択文字列または空欄で履歴検索を開く |
| `clear_scrollback()` | なし | スクロール履歴を消去する |
| `scroll_by_prompt(prompts)` | 整数（`-32768`〜`32767`、負数で上） | OSC 133 のプロンプト単位で移動する（[シェル統合](index.md#shell-integration)） |
| `scroll_by_page(pages)` | 整数（`-32768`〜`32767`、負数で上） | 表示行数 × `pages` 行スクロールする |
| `scroll_by_line(lines)` | 整数（`-32768`〜`32767`、負数で上） | 指定行数スクロールする |

## コピー・貼り付け・送信（5 種） { #clipboard-send }

| アクション | 引数・範囲 | 動作 |
| --- | --- | --- |
| `activate_copy_mode()` | なし | キーボードで選択するコピーモードを開始する |
| `copy_to()` | なし | 選択範囲をクリップボードへコピーする |
| `paste_from()` | なし | クリップボードから貼り付ける。ローカルの非共有セッションでは、アプリが対応していれば貼り付けイベントも使用する |
| `copy_or_interrupt()` | なし | 選択範囲があればコピー、なければ割り込み（Ctrl+C / ETX） |
| `send_string(text)` | 文字列 `text` | 指定文字列をペインへ送信する |

## キーテーブル・パレット・設定（4 種） { #keys-config }

| アクション | 引数・範囲 | 動作 |
| --- | --- | --- |
| `activate_command_palette()` | なし | コマンドパレットを開く |
| `activate_key_table(opts)` | `{ name = string, one_shot? = boolean }`（`one_shot` 省略時は `true`） | `keymap.set(name, ...)` で登録したキーテーブルを有効化する |
| `pop_key_table()` | なし | 有効なキーテーブルを 1 段解除する |
| `reload_configuration()` | なし | 設定ファイルを強制再読み込みする。実行中の Orzma v2 ページは再読み込みしない |

## 外観・ウィンドウ・フォーカス（9 種） { #appearance-window }

| アクション | 引数・範囲 | 動作 |
| --- | --- | --- |
| `release_webview_focus()` | なし | WebView にあるフォーカスを端末へ戻す |
| `minimize_window()` | なし | ウィンドウを最小化する |
| `toggle_maximize_window()` | なし | ウィンドウの最大化を切り替える |
| `toggle_full_screen()` | なし | ボーダレス全画面表示を切り替える |
| `toggle_backdrop()` | なし | Acrylic 背景と透過背景（不透明度は `backdrop_toggle_opacity`、既定 `0.7`）を切り替える |
| `increase_font_size()` | なし | `font_zoom_factor` 倍（既定 1.1、上限 256 pt）に 1 段階拡大する |
| `decrease_font_size()` | なし | 1 段階縮小する（下限は `font_size` と `1` の小さい方） |
| `reset_font_size()` | なし | フォントのズームを元に戻す |
| `set_cursor_color(color?)` | 任意の `#RRGGBB` 文字列（省略または `nil` で解除） | ウィンドウ単位でカーソル色を一時上書きする。設定再読み込みで解除される。形式は実行時に検証されるため、正しい `#RRGGBB` を指定する（[実例](keys.md#command-finished)） |

## イベント API（2 種）とペイン選択・登録の契約 { #events }

シェルからの通知を受けてアクションを返す API が 2 つあります。実用例は [ユーザー変数でアクションを実行する](keys.md#user-var-actions) と [コマンドの終了通知](keys.md#command-finished) を参照してください。

| API | 引数 | ハンドラへ渡るフィールド | 戻り値 | 再登録 |
| --- | --- | --- | --- | --- |
| `laztty.on_user_var_set(name, handler)` | `name`: UTF-8 1〜128 バイト（`;`・`=`・制御文字不可）<br>`handler`: 関数または `laztty.Action` | `event.pane_id`（整数）、`event.name`（文字列）、`event.value`（Base64 デコード済み UTF-8、最大 4096 バイト） | `laztty.Action` または `nil` | 同名の最後の登録が有効 |
| `laztty.on_command_finished(handler)` | `handler`: 関数のみ（アクション直渡し不可） | `event.pane_id`（整数）、`event.exit_code`（整数） | `laztty.Action` または `nil` | 最後の登録が有効 |

### 共通の実行契約

- **登録タイミング**: どちらも設定ファイルの読み込み中にのみ呼び出せます。各ウィンドウで設定を再読み込みすると登録が置き換わります。
- **対象ペインの選択**: コールバックが実行されるのは、**フォーカス中のウィンドウで現在選択されているペイン**からのイベントのみです。非フォーカス中や別ペインからのイベントは実行されません。フォーカスを失うと保留中のイベントは破棄されます。
- **キューと実行時間の上限**: 未処理イベントのキュー上限は **256 件** です。1 回のコールバックのタイムアウトは **10 ms**、1 回の起床あたり最大 **16 件 / 合計 4 ms** まで処理します。`on_user_var_set` では同じ値の連続通知も個別に処理されます。
- **エラー時の扱い**: ウィンドウのタイトルバーに短い通知を表示します。
- **戻り値のアクション**: コールバックから上の表のアクションを返せます。イベント内で参照する `activate_key_table` のテーブル名や `set_cursor_color` の色文字列は実行時に評価されるため、存在するテーブル名と正しい `#RRGGBB` を指定してください。

### キーに割り当てた関数 { #key-functions }

`keymap.set` の第 3 引数（`rhs`）には関数も指定できます。実用例は [キーに関数を割り当てる](keys.md#key-functions) を参照してください。

| 引数 | 戻り値 | 呼び出し時点 |
| --- | --- | --- |
| `event.pane_id`（整数）、`event.user_vars`（ユーザー変数名から Base64 デコード済みの値への表） | `laztty.Action` または `nil`（キーをペインへ送る） | 割り当てたキーを押したとき |

- **対象ペイン**: フォーカス中のウィンドウで選択しているペインの状態を渡します。
- **WebView**: WebView にフォーカスがあるときは呼び出しません。通常の割り当てはキーを WebView へ渡し、Leader の後やキーテーブル内のキーは割り当てのないキーと同じく消費します。
- **キーリピート**: 押し始めに `nil` でペインへ送ったキーのリピートは関数を呼ばずに同じペインへ送り、アクションを実行したキーのリピートは関数を呼び直してアクションだけを実行します。
- **実行時間の上限**: キー入力の処理中に同期で実行し、上限はイベントと同じ **10 ms** です。
- **エラー時の扱い**: タイムアウト、実行時エラー、アクション以外の戻り値では、イベントと同じ場所にエラーを表示し、キーをペインへ送ります。返したアクションの実行に失敗した場合（例: `set_cursor_color` の色指定が不正）は、エラーを表示してキーを消費します。
- **`IS_NVIM` の自動消去**: シェルが OSC 133 のプロンプト開始（`133;A`）を送ると、そのペインのユーザー変数 `IS_NVIM` を取り除きます。他のユーザー変数は残ります。空の値を送ったユーザー変数は取り除かれず、空文字列として残ります。
