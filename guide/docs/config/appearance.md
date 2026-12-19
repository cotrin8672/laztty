# フォント・背景・カーソル

以下の例は `local config = laztty.config_builder()` と `return config` の間に置きます。全項目の型・範囲・反映時期は [設定項目リファレンス](reference.md#font-window) を参照してください。

## フォントと背景透過

```lua
config.font = laztty.font('Cascadia Mono')
config.font_size = 13.5
config.win32_system_backdrop = 'Acrylic'
config.window_background_opacity = 0.85
```

| 項目 | 値 | 効果 |
| --- | --- | --- |
| `font` | `laztty.font('ファミリー名')` | インストール済みのフォントを指定。ファイル内省略時は端末の既定フォント |
| `font_size` | 0 より大きく 256 以下の数値 | ポイント単位。ファイル内省略時は 12 pt（設定ファイルなしの組み込みプロファイルは 11 pt） |
| `win32_system_backdrop` | `'Acrylic'`、`'Disable'` | Windows 11 の Desktop Acrylic を使うと、背景が外周とペイン間の余白に透け、角丸ペインには薄い色が重なる |
| `window_background_opacity` | 0〜1 の数値 | 低いほどデスクトップが透け、1 で不透明。Acrylic 省略時は 0.55、Acrylic なしで 1 未満にすると透過背景 |

Acrylic で起動したウィンドウでは、`ToggleBackdrop`（[アクション一覧](actions.md#appearance-window)）で背景を切り替えても、角丸ペインの位置と端末の行数・列数は維持されます。切り替え先の不透明度は `backdrop_toggle_opacity`（既定 `0.7`）で変更できます。背景透過は既定背景に適用し、文字色やアプリがセルに指定した背景色は維持します。

## カーソルの形と点滅

```lua
config.default_cursor_style = 'BlinkingBar'
config.cursor_blink_rate = 500
config.cursor_jump_trail = true  -- 任意。長距離移動の着地点に短い残像を表示
```

| 形 | 点灯したまま | 点滅 |
| --- | --- | --- |
| ブロック | `SteadyBlock` | `BlinkingBlock` |
| 縦線 | `SteadyBar` | `BlinkingBar` |
| 下線 | `SteadyUnderline` | `BlinkingUnderline` |

`default_cursor_style` は端末の初期形状です。アプリが形状を指定したときはそちらを使います。`cursor_blink_rate` は点滅の切り替え間隔（1 以上の整数ミリ秒、既定は 500）です。常時点灯にするには上の表から `Steady` で始まる値を選びます。コマンド結果などに応じてウィンドウのカーソル色を一時変更する例は [キーマップとイベント（コマンドの終了通知）](keys.md#command-finished) にあります。

`cursor_jump_trail` は既定で無効です。有効にすると、表示中の主カーソルが同じペイン内で6セル以上移動したとき、縦・横・斜めとも即座に着地し、移動方向を示す短い残像が75 msで消えます。短い移動は従来と同じ40 msの補間です。アプリが隠したカーソルは表示しません。Windowsのアニメーション効果をオフにすると、どちらも無効になります。


## 端末・カーソル・ペインの色 { #colors }

```lua
config.colors = {
  foreground = '#e6e8eb',
  background = '#171a20',
  cursor_bg = '#ffd166',
  cursor_fg = '#171a20',
  cursor_border = '#ffd166',
  pane_focus_glow = '#9dc7f4',
  split = '#7b8496',
  selection_fg = '#ffffff',
  selection_bg = '#3c4048',
  compose_cursor = '#ffbd5e',
}
```

色は `#RRGGBB` 形式で、変更したい項目だけ指定します。`colors` では上記に加えて、ANSI 通常色 8 色の `ansi` と高輝度色 8 色の `brights`（各 `#RRGGBB` × 8 の配列）を含む全 12 項目を設定できます。

- `foreground` / `background`: 端末の既定の文字色と背景色。
- `cursor_bg` / `cursor_fg` / `cursor_border`: カーソル本体、ブロックカーソルに重なる文字、輪郭の色。
- `pane_focus_glow`: Acrylic 使用時のアクティブペインの光彩色（省略時は `#8edbb4`）。フォーカスを外すと消えます。
- `split`: ペインの分割線の色。
- `selection_fg` / `selection_bg`: 選択範囲と履歴検索の一致強調の文字色・背景色。
- `compose_cursor`: Leader キー待機中および IME 変換中のカーソル色。

端末色（`foreground`・`background`・`ansi`・`brights`・`cursor_*`）はセッションで共有し、[共有設定を更新できるウィンドウ](index.md#reload)で再読み込みすると更新されます。`pane_focus_glow`・`split`・`compose_cursor` などは各ウィンドウの設定を使います。全 12 項目の表は [設定項目リファレンス（`colors`）](reference.md#colors-fields) を参照してください。

## ウィンドウ枠・ズーム・サイドバー

ズーム倍率、合成太字、ウィンドウ枠、タブサイドバーおよび上端ホバーのタイトルバーの配色と幅も外観に合わせて調整できます。

```lua
config.font_zoom_factor = 1.15
config.synthetic_bold = true
config.window_decorations = 'RESIZE'
config.backdrop_toggle_opacity = 0.7
config.status_line = {
  background = '#181825',
  surface = '#313244',
  accent = '#89b4fa',
  tab_max_width = 24,
  directory_max_width = 10,
}
```

- `window_decorations` は `'RESIZE'`（タイトルバーなし・リサイズ枠あり。上端ホバーでタイトルバーが開き、Windows 11 標準と同じ見た目のウィンドウボタンを表示。最大化ボタンではスナップレイアウトを選べる）または `'TITLE | RESIZE'`（別名 `'TITLE|RESIZE'`・`'FULL'`）を選べます。
- タブ一覧は左サイドバーに表示されます。`status_line` でサイドバーと上端ホバーのタイトルバーの配色・幅を調整します（`show_status_line` は互換性のために受理されますが、下部ステータスバー廃止に伴い現在の描画では使用されません）。
- 起動時のウィンドウ寸法や最大化は `initial_cols`・`initial_rows`・`start_maximized` で指定できます（[設定項目リファレンス](reference.md#launch-terminal)）。
