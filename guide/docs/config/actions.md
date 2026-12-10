# アクション・イベント一覧

`laztty.action` が提供する全 **39 アクション** を用途別に引けます。キー割り当ての書き方と実用例は [キーマップとイベント](keys.md)、設定項目全体は [設定項目リファレンス](reference.md) を参照してください。

- [起動・ランチャー（7 種）](#launch) · [ペイン・タブ操作（8 種）](#panes-tabs) · [スクロール・履歴・検索（5 種）](#scroll-search)
- [コピー・貼り付け・送信（5 種）](#clipboard-send) · [キーテーブル・パレット・設定（5 種）](#keys-config) · [外観・ウィンドウ・フォーカス（9 種）](#appearance-window)
- [イベント API（2 種）とペイン選択・登録の契約](#events)

## 呼び出し方と名前付きセッションの対応

- 全 39 種を **snake_case** の関数で呼び出します（例: `act.spawn_tab()`、`act.set_cursor_color('#9ad794')`）。laztty の他の Lua API と同じ命名です。
- WezTerm の設定から移行しやすいよう、**PascalCase** の別名も受け付けます。引数なしの別名（例: `act.SpawnTab`）は値のままでも呼び出しても使えます。
- キーにはアクションの代わりに関数も割り当てられます。契約は[キーに割り当てた関数](#key-functions)を参照してください。
- 名前付きセッション（`laztty session new` / `attach`）では、**11 種が未対応**です（`show_launcher`、`spawn_window`、`spawn_command_in_new_window`、`spawn_ssh_in_new_window`、`search`、`clear_scrollback`、`activate_copy_mode`、`copy_to`、`activate_command_palette`、`reload_configuration`、`release_webview_focus`）。接続中のウィンドウでこれらを実行すると、タイトルバーに短い通知を表示して操作を続けます。

## 起動・ランチャー（7 種） { #launch }

| アクション（snake_case / PascalCase） | 引数・範囲 | 動作 | 名前付きセッション |
| --- | --- | --- | --- |
| `show_launcher()` / `ShowLauncher` | なし | `launch_menu` と起動操作を選ぶランチャーを開く | <span class="laztty-badge laztty-badge--no">未対応</span> |
| `spawn_tab()` / `SpawnTab` | なし | 既定シェルで新しいタブを開く | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `spawn_command_in_new_tab(cmd)` / `SpawnCommandInNewTab(cmd)` | `{ args = string[], cwd? = string, label? = string }`（`args[1]` は空白以外の文字列） | 指定コマンドで新しいタブを開く。名前付きセッションで `cwd` が UTF-8 で表せない場合は通知して中断 | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `spawn_ssh_in_new_tab(profile)` / `SpawnSshInNewTab(profile)` | `{ host = string }`（`~/.ssh/config` の Host 名。英数字・`.`・`_`・`-`、先頭 `-` 不可） | 指定 SSH プロファイルで新しいタブを開く（[実例](keys.md#ssh-profiles)） | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `spawn_window()` / `SpawnWindow` | なし | 既定シェルで新しいウィンドウを開く（起動時のウィンドウ系 CLI 引数を引き継ぐ） | <span class="laztty-badge laztty-badge--no">未対応</span> |
| `spawn_command_in_new_window(cmd)` / `SpawnCommandInNewWindow(cmd)` | `{ args = string[], cwd? = string, label? = string }` | 指定コマンドで新しいウィンドウを開く | <span class="laztty-badge laztty-badge--no">未対応</span> |
| `spawn_ssh_in_new_window(profile)` / `SpawnSshInNewWindow(profile)` | `{ host = string }` | 指定 SSH プロファイルで新しいウィンドウを開く | <span class="laztty-badge laztty-badge--no">未対応</span> |

## ペイン・タブ操作（8 種） { #panes-tabs }

方向指定（`direction`）は `'Left'` / `'Right'` / `'Up'` / `'Down'` で、大文字小文字を区別しません。

| アクション（snake_case / PascalCase） | 引数・範囲 | 動作 | 名前付きセッション |
| --- | --- | --- | --- |
| `split_pane(opts)` / `SplitPane(opts)` | `{ direction = Direction }` | 現在のペインを分割（SSH ペインでは同じ接続先の新しい SSH シェルを開く） | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `activate_pane_direction(dir)` / `ActivatePaneDirection(dir)` | `Direction` | 指定方向の隣接ペインへフォーカスを移す | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `adjust_pane_size(dir, cells)` または `adjust_pane_size({ dir, cells })` / `AdjustPaneSize(...)` | `Direction`, 整数 `cells`（`1`〜`65535`） | アクティブな分割境界をセル単位で調整する | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `adjust_sidebar_width(columns)` / `AdjustSidebarWidth(columns)` | 0 以外の整数 `columns`（`-32768`〜`32767`、正で広げる） | このウィンドウのタブサイドバーの幅を列単位で変える。サイドバー境界のドラッグと同じく、サイドバーの最小幅と端末の最小列数で制限される。設定ファイルは書き換えず、設定の再読み込みで `status_line.tab_max_width` の幅に戻る | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `activate_tab_relative(offset)` / `ActivateTabRelative(offset)` | 整数 `offset`（`i32`、例: `-1`, `1`） | 現在のタブから相対移動する | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `activate_tab(index)` / `ActivateTab(index)` | 整数 `index`（`0` 始まり、負数は末尾基準） | 指定番号のタブを選択する。正の範囲外は無視し、タブ数を超える負数は先頭タブ `0` に丸める | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `close_current_pane(opts)` / `CloseCurrentPane(opts)` | `{ confirm = boolean }`（必須） | 現在のペインを閉じる。`confirm = true` で確認ダイアログを表示 | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `close_current_tab(opts)` / `CloseCurrentTab(opts)` | `{ confirm = boolean }`（必須） | 現在のタブを閉じる。`confirm = true` で確認ダイアログを表示 | <span class="laztty-badge laztty-badge--ok">対応</span> |

## スクロール・履歴・検索（5 種） { #scroll-search }

| アクション（snake_case / PascalCase） | 引数・範囲 | 動作 | 名前付きセッション |
| --- | --- | --- | --- |
| `search(source)` / `Search(source)` | `'CurrentSelectionOrEmptyString'`（固定） | 選択文字列または空欄で履歴検索を開く | <span class="laztty-badge laztty-badge--no">未対応</span> |
| `clear_scrollback(target)` / `ClearScrollback(target)` | `'ScrollbackOnly'`（固定） | スクロール履歴を消去する | <span class="laztty-badge laztty-badge--no">未対応</span> |
| `scroll_by_prompt(prompts)` / `ScrollByPrompt(prompts)` | 整数（`-32768`〜`32767`、負数で上） | OSC 133 のプロンプト単位で移動する（[シェル統合](index.md#shell-integration)） | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `scroll_by_page(pages)` / `ScrollByPage(pages)` | 整数（`-32768`〜`32767`、負数で上） | 表示行数 × `pages` 行スクロールする | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `scroll_by_line(lines)` / `ScrollByLine(lines)` | 整数（`-32768`〜`32767`、負数で上） | 指定行数スクロールする | <span class="laztty-badge laztty-badge--ok">対応</span> |

## コピー・貼り付け・送信（5 種） { #clipboard-send }

| アクション（snake_case / PascalCase） | 引数・範囲 | 動作 | 名前付きセッション |
| --- | --- | --- | --- |
| `activate_copy_mode()` / `ActivateCopyMode` | なし | キーボードで選択するコピーモードを開始する | <span class="laztty-badge laztty-badge--no">未対応</span> |
| `copy_to(target)` / `CopyTo(target)` | `'Clipboard'`（固定） | 選択範囲をクリップボードへコピーする | <span class="laztty-badge laztty-badge--no">未対応</span> |
| `paste_from(target)` / `PasteFrom(target)` | `'Clipboard'`（固定） | クリップボードから貼り付ける（通常 GUI ではアプリ対応時に貼り付けイベントも使用、名前付きセッションではテキスト貼り付け） | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `copy_or_interrupt()` / `CopyOrInterrupt` | なし | **通常 GUI**では選択範囲があればコピー、なければ割り込み（Ctrl+C / ETX）。名前付きセッションの `CopyOrInterrupt` は割り込みのみ | <span class="laztty-badge laztty-badge--diff">割り込みのみ</span> |
| `send_string(text)` / `SendString(text)` | 文字列 `text` | 指定文字列をペインへ送信する | <span class="laztty-badge laztty-badge--ok">対応</span> |

## キーテーブル・パレット・設定（5 種） { #keys-config }

| アクション（snake_case / PascalCase） | 引数・範囲 | 動作 | 名前付きセッション |
| --- | --- | --- | --- |
| `activate_command_palette()` / `ActivateCommandPalette` | なし | コマンドパレットを開く | <span class="laztty-badge laztty-badge--no">未対応</span> |
| `activate_key_table(opts)` / `ActivateKeyTable(opts)` | `{ name = string, one_shot? = boolean }`（`one_shot` 省略時は `true`） | `key_tables[name]` を有効化する。`keys` / `key_tables` から参照する名前は読み込み時に存在検証される | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `pop_key_table()` / `PopKeyTable` | なし | 有効なキーテーブルを 1 段解除する | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `disable_default_assignment()` / `DisableDefaultAssignment` | なし | 同じキー（`keys` 内または同じ `key_tables` 内）で先に登録された割り当てを取り除く互換アクション | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `reload_configuration()` / `ReloadConfiguration` | なし | 設定ファイルを強制再読み込みする（設定に変更がなくても WebView を再読み込み） | <span class="laztty-badge laztty-badge--no">未対応</span> |

## 外観・ウィンドウ・フォーカス（9 種） { #appearance-window }

| アクション（snake_case / PascalCase） | 引数・範囲 | 動作 | 名前付きセッション |
| --- | --- | --- | --- |
| `release_webview_focus()` / `ReleaseWebViewFocus` | なし | WebView にあるフォーカスを端末へ戻す | <span class="laztty-badge laztty-badge--no">未対応</span> |
| `minimize_window()` / `MinimizeWindow` | なし | ウィンドウを最小化する | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `toggle_maximize_window()` / `ToggleMaximizeWindow` | なし | ウィンドウの最大化を切り替える（通常 GUI では全画面中なら解除して切り替え） | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `toggle_full_screen()` / `ToggleFullScreen` | なし | ボーダレス全画面表示を切り替える | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `toggle_backdrop()` / `ToggleBackdrop` | なし | Acrylic 背景と透過背景（不透明度は `backdrop_toggle_opacity`、既定 `0.7`）を切り替える | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `increase_font_size()` / `IncreaseFontSize` | なし | `font_zoom_factor` 倍（既定 1.1、上限 256 pt）に 1 段階拡大する | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `decrease_font_size()` / `DecreaseFontSize` | なし | 1 段階縮小する（下限は `font_size` と `1` の小さい方） | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `reset_font_size()` / `ResetFontSize` | なし | フォントのズームを元に戻す | <span class="laztty-badge laztty-badge--ok">対応</span> |
| `set_cursor_color(color?)` / `SetCursorColor(color?)` | 任意の `#RRGGBB` 文字列（省略または `nil` で解除） | ウィンドウ単位でカーソル色を一時上書きする。設定再読み込みで解除される。形式は実行時に検証されるため、正しい `#RRGGBB` を指定する（[実例](keys.md#command-finished)） | <span class="laztty-badge laztty-badge--ok">対応</span> |

## イベント API（2 種）とペイン選択・登録の契約 { #events }

シェルからの通知を受けてアクションを返す API が 2 つあります。実用例は [ユーザー変数でアクションを実行する](keys.md#user-var-actions) と [コマンドの終了通知](keys.md#command-finished) を参照してください。

| API | 引数 | ハンドラへ渡るフィールド | 戻り値 | 再登録 |
| --- | --- | --- | --- | --- |
| `laztty.on_user_var_set(name, handler)` | `name`: UTF-8 1〜128 バイト（`;`・`=`・制御文字不可）<br>`handler`: 関数または `laztty.Action` | `event.pane_id`（整数）、`event.name`（文字列）、`event.value`（Base64 デコード済み UTF-8、最大 4096 バイト） | `laztty.Action` または `nil` | 同名の最後の登録が有効 |
| `laztty.on_command_finished(handler)` | `handler`: 関数のみ（アクション直渡し不可） | `event.pane_id`（整数）、`event.exit_code`（整数） | `laztty.Action` または `nil` | 最後の登録が有効 |

### 共通の実行契約

- **登録タイミング**: どちらも設定ファイルの読み込み中にのみ呼び出せます。通常 GUI では設定の再読み込みで登録が置き換わり、名前付きセッションでは GUI が接続し直したときに設定を読み込んで登録します。
- **対象ペインの選択**: コールバックが実行されるのは、**フォーカス中のウィンドウで現在選択されているペイン**からのイベントのみです。非フォーカス中や別ペインからのイベントは実行されません（名前付きセッションでは非フォーカス時に保留中のイベントキューを破棄します）。
- **キューと実行時間の上限**: 未処理イベントのキュー上限は **256 件** です。1 回のコールバックのタイムアウトは **10 ms**、1 回の起床あたり最大 **16 件 / 合計 4 ms** まで処理します。`on_user_var_set` では同じ値の連続通知も個別に処理されます。
- **エラー時の扱い**: 通常 GUI ではイベント実行時の最初のエラーを画面下端（および標準エラー）へ表示し、設定を再読み込みすると表示をリセットします。名前付きセッションではウィンドウのタイトルバーに短い通知を表示します。
- **戻り値のアクション**: コールバックが返したアクションも、名前付きセッションでは上の表と同じ 11 種が未対応です。イベント内で参照する `activate_key_table` のテーブル名や `set_cursor_color` の色文字列は実行時に評価されるため、存在するテーブル名と正しい `#RRGGBB` を指定してください。

### キーに割り当てた関数 { #key-functions }

`config.keys`・`config.key_tables` の `action` と `keymap.set` の第 2 引数には関数も指定できます。実用例は [キーに関数を割り当てる](keys.md#key-functions) を参照してください。

| 引数 | 戻り値 | 呼び出し時点 |
| --- | --- | --- |
| `event.pane_id`（整数）、`event.user_vars`（ユーザー変数名から Base64 デコード済みの値への表） | `laztty.Action` または `nil`（キーをペインへ送る） | 割り当てたキーを押したとき |

- **対象ペイン**: フォーカス中のウィンドウで選択しているペインの状態を渡します。
- **WebView**: WebView にフォーカスがあるときは呼び出しません。通常の割り当てはキーを WebView へ渡し、Leader の後やキーテーブル内のキーは割り当てのないキーと同じく消費します。
- **キーリピート**: 通常 GUI ではリピートごとに呼び出します。名前付きセッションでは、押し始めに `nil` でペインへ送ったキーのリピートは関数を呼ばずに同じペインへ送り、アクションを実行したキーのリピートは関数を呼び直してアクションだけを実行します。
- **実行時間の上限**: キー入力の処理中に同期で実行し、上限はイベントと同じ **10 ms** です。
- **エラー時の扱い**: タイムアウト、実行時エラー、アクション以外の戻り値では、イベントと同じ場所にエラーを表示し、キーをペインへ送ります。返したアクションの実行に失敗した場合（例: `set_cursor_color` の色指定が不正）は、エラーを表示してキーを消費します。
- **`IS_NVIM` の自動消去**: シェルが OSC 133 のプロンプト開始（`133;A`）を送ると、そのペインのユーザー変数 `IS_NVIM` を取り除きます。他のユーザー変数は残ります。空の値を送ったユーザー変数は取り除かれず、空文字列として残ります。
