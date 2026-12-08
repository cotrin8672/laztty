# フォント・背景・カーソル

以下の例は `config_builder()` と `return config` の間に置きます。

## フォントと背景透過

```lua
config.font = laztty.font('Cascadia Mono')
config.font_size = 13.5
config.win32_system_backdrop = 'Acrylic'
config.window_background_opacity = 0.85
```

| 項目 | 値 | 効果 |
| --- | --- | --- |
| `font` | `laztty.font('ファミリー名')` | インストール済みのフォントを指定。省略時は端末の既定フォント |
| `font_size` | 0 より大きく 256 以下の数値 | ポイント単位。省略時は 12 pt |
| `win32_system_backdrop` | `'Acrylic'`、`'Disable'` | Windows 11 の Desktop Acrylic を使うと、背景が外周とペイン間の余白に透け、角丸ペインには薄い色が重なる |
| `window_background_opacity` | 0〜1 の数値 | 低いほどデスクトップが透け、1 で不透明。Acrylic 使用時は 0 でもカードの色が残る |

Acrylic で起動したウィンドウでは、`ToggleBackdrop` で背景を切り替えても、角丸ペインの位置と端末の行数・列数は維持されます。背景透過は既定背景に適用します。文字色やアプリがセルに指定した背景色は維持します。

## カーソルの形と点滅

```lua
config.default_cursor_style = 'BlinkingBar'
config.cursor_blink_rate = 500
```

| 形 | 点灯したまま | 点滅 |
| --- | --- | --- |
| ブロック | `SteadyBlock` | `BlinkingBlock` |
| 縦線 | `SteadyBar` | `BlinkingBar` |
| 下線 | `SteadyUnderline` | `BlinkingUnderline` |

`default_cursor_style` は端末の初期形状です。アプリが形状を指定したときはそちらを使います。`cursor_blink_rate` は点滅の切り替え間隔（ミリ秒、初版では正の整数、既定は 500）です。常時点灯にするには上の表から `Steady` で始まる値を選びます。

## 端末・カーソル・ペインの色

```lua
config.colors = {
  foreground = '#e6e8eb',
  background = '#171a20',
  cursor_bg = '#ffd166',
  cursor_fg = '#171a20',
  cursor_border = '#ffd166',
  pane_focus_glow = '#9dc7f4',
}
```

色は `#RRGGBB` 形式で、変更したい項目だけ指定します。`foreground` と `background` は端末の既定の文字色と背景色です。`cursor_bg` はカーソル本体、`cursor_fg` はブロックカーソルに重なる文字、`cursor_border` はカーソルの輪郭に使う色です。

`pane_focus_glow` は Acrylic 使用時のアクティブペインの光彩色です。省略時は `#8edbb4` を使います。選択したペインの角丸に沿って細い光が付き、ウィンドウからフォーカスを外すと消えます。
