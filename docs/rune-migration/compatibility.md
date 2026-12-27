# 移植先 API と着手前に解消する差分

[PR 一覧](README.md) · [試験手順](validation.md)。以下の上流リンクはすべて同じ調査 SHA。ソースにあることと、laztty の feature で実際に利用できることを区別する。G1–G3 は PR 1 の前提、W1–W3 は PR 2 の前提（PR 2 は上流の W1 API ができるまで保留）。

## G1 — 端末グリッドと文字

[現行 RuneGrid](../../crates/terminal-render/src/rune_grid.rs) は `Cx`・`El`・`Env`・`Runtime`・`grid` で内容を組み、`Instance` と `Renderer` を使う。[新 Renderer](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-render-core/src/lib.rs#L850) と [draw_range](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-render-core/src/draw.rs#L64) は `rune_gpu::Device`・`TextureFormat`・`RenderPass` を取る。`rune::render` の再公開を先に試し、不足時だけ同一 rev の直接依存にする。

1. [feature 定義](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune/Cargo.toml)から `default-features = false`、従来の `embedded-fonts`・`png` に `terminal-grid` を明示して試す。`terminal-grid` は `full-runtime` を伴う。`direct-dx12` の要否は実際の選択と feature tree で判定する。既定 feature 全有効で通した結果を採用しない。
2. [テキストの公開型](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-text/src/exports.rs)に合わせ、`ligature_gpu.rs` と `audit/reference.rs` の `parley::PositionedLayoutItem::GlyphRun` を `rune::text::PositionedItem::GlyphRun` へ。`line.items()`、`run.glyphs()`、ID と位置の意味を照合。監査側を製品側と同じ計算に置換して差を隠さない。
3. `rune_font.rs::with_nerd_families` は [installed_families](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-text-fonts/src/fonts/system_fonts/installed.rs#L87) の各 `name()` を使う。空の私有コレクションは代替にならない。候補順、重複、未導入時のフォールバックを保ち、`bounds`・`color_fonts`・`mask_probe` と `audit/typography.rs` も確認。
4. `ligature_gpu.rs` と同じ HWND なしの device 初期化から `Rgba8Unorm`、コピー、行パディング除去、CPU 読み戻しまで通す。`lib.rs` の `last_texture` も置換対象。1 行の ASCII・全角・結合文字・リガチャを同じセル幅でオフスクリーンに描いて読み戻す。背景範囲と本文範囲を別に描けること、カーソルで分断した演算子が隣セルにはみ出さないことが最低条件。フォント変更による差はセル寸法・基準線・実画素を分けて説明する。

[measure.rs](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-text/src/measure.rs) では `ascii_metrics(TextStyle) -> Option<([f32; 95], f32, bool)>`、`ink(&str, TextStyle) -> Option<TextInk>`、`lend<R>(&mut TextSystem, impl FnOnce() -> R) -> R`。`RichLayoutOptions` と `LineHeightMode` は再公開されている。lite 版では計測が `None` になるため、`rune_font.rs` の初期化・行高・計測を実フォントで試し、構造体のフィールド差分も確認する。

## G2 — 自前のシェーダーと描画順

[frame_render.rs](../../crates/terminal-render/src/frame_render.rs) の `present_frame` → `render_with_style` → 各 encode → submit/present を維持する。`gpu_buffer.rs` の確保・更新、`background`、`images`、`rune_grid/{prepare,rows,tiles,overlays,pane_tint}`、`ligature_gpu/cursor`、`test_support.rs` の GPU 型をまとめて確認する。セル生成や端末状態には新 GPU 型を広げない。

- `chrome_shapes.wgsl` と `pane_cards/surface.wgsl` は Rune 内蔵 DXBC だけでは検証できない。[WGSL フック](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-gpu/src/wgsl_hooks.rs)と [rune-wgsl-gpu](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-wgsl-gpu/src/lib.rs) の `install()` が有効な構成を確認。自動登録の有無を調べ、必要時だけ生成前に登録する。フラグや関数の存在だけで合格にしない。
- 両方の実ファイルで pipeline を作り、頂点属性・バインド・ブレンド・scissor を使って奇数寸法に描き、カード内外と角の画素を比較する。変換不能なら診断を最小化して上流へ。無描画や旧 wgpu への迂回は不可。
- 背景面と単一面、カード有無を分ける。セルパスの `BelowBackground` → セル背景 → `BelowText` → 本文 → 分割線 → `AboveText` を守り、フッターと chrome のクリップ、カード合成での二重描画を確認。画像のない領域でも RGB と alpha を別々に比較する。

## G3 — DirectComposition の二経路と WARP

[GpuSurface](../../crates/terminal-render/src/gpu_surface.rs) が DX12 と提示先を所有し、[Composition](../../crates/terminal-render/src/gpu_surface/composition.rs) が Visual を管理する。HWND に新しいルートを別途作らない。**通常の swapchain が動いても WebView2 併用経路の証明にはならない。**

| 経路 | 上流で確認した入口 | 事前に試すこと |
|---|---|---|
| 通常 | [SurfaceTargetUnsafe::CompositionVisual](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-gpu/src/dx12/exports/mod.rs#L204) → `Dx12Surface::for_composition_visual` | 非表示 HWND の既存 Visual に前景と背景を別々に接続。premultiplied alpha、サイズ変更、最小化復帰、破棄・再生成を試す。Visual より先に surface を解放する。 |
| transactional | [composition_surface.rs](../../crates/terminal-render/src/composition_surface.rs) は `d3d11_interop` の `create_d3d11_device_for_luid`・`create_shared_fence`・`create_shared_render_target` を使い、D3D12 の描画先を D3D11 の共有テクスチャとして開く。D3D12 の完了を ready フェンスで通知し、D3D11 のコピー後に release フェンスを通知して次の D3D12 描画を待たせる。 | 既存 Visual 追加後、前景・背景を `BeginDraw` の offset にコピーし、WebView の位置更新と同じ commit に載せる。途中失敗時は片面だけを公開しない。 |
| ソフトウェア | [adapter](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-gpu/src/dx12/device/adapter.rs) の WARP 選択と `Device::poll` | 実際の adapter を記録。前景・背景別の中間面から全面コピーを同一 submit に含める。タイムアウト後の非ブロック確認と device lost を区別する。実 GPU に一律の完了待ちを追加しない。 |

実施済みの PR 1 は上表のとおり `d3d11_interop` の共有テクスチャ・共有フェンス経路へ置き換えた。Rune の `d3d11_interop` は公開 API だが `raw_queue` は公開されていないため、D3D11On12 の同一 queue 依存をやめた。

COM ラッパーの型が違うため、所有権移転と借用、参照カウント、リソース状態、Acquire/Release、Flush、失敗時の EndDraw を検証する。必要な公開 API がなければ PR 1 を止め、上流に狭いアクセサーを提案。非公開フィールドへの依存、型の transmute、別 device 間の共有で埋めない。

## W1 — メッセージ変換前の IME 制御

以前は [gui.rs](../../crates/laztty/src/gui.rs) の `with_msg_hook` で leader 待ちに `TranslateMessage` を飛ばしていた。[Rune の Windows ループ](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-window/src/win32/event_loop.rs#L433) は取り出した MSG を無条件に変換してから dispatch し、[Windows 拡張](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-window/src/platform/windows.rs) に同等のフックはない。

**フックなしの回避策（試作）**：次のキーの WndProc では遅いが、leader 自体のメッセージを dispatch している間なら間に合う。Windows はキーをスレッドが取り出す時点で、その時のフォーカスウィンドウの入力コンテキストに従って IME へ渡す。そこで [dispatch.rs](../../crates/laztty/src/host/dispatch.rs) は leader を認識した dispatch、またはキーテーブル（resize などのモード）に入った dispatch の直後、次のメッセージを取り出す前に `Window::set_ime_allowed(false)`（`ImmAssociateContextEx(hwnd, NULL, IACE_CHILDREN)`）で IME を外し、leader が終わってキーテーブルも残っていないとき、または WebView がフォーカスを取ったら `set_ime_allowed(true)`（`IACE_DEFAULT`）で既定コンテキストを戻す。既定コンテキストは破棄されないので、IME のオン・オフと入力モードは保たれる。外している間の次のキーは IME オフ時と同じく普通の `WM_KEYDOWN`・`WM_CHAR` として届く。`rune-window` にも同じ意味の `set_ime_allowed` があり、UI スレッドから呼べば同期で実行され、イベントは WndProc 内で即時に（再入時はバッファして同じ WndProc 内で）配送されるので、そのまま移せる見込み。`rune-window` 版は外すときに組成を取り消して `Ime::Disabled` を送るが、leader 待ちには組成がないので影響しない。

日本語 IME の実機確認が済むまでは仮説扱い。確認項目：IME オンのまま `<leader>` の次のキーが組成や候補に取られずショートカットとして効く、leader の後も IME のオン・ローマ字ひらがなの状態が戻る、`<leader>` を押して期限まで待っても IME が戻る、WebView 内の入力に影響しない、Microsoft IME（TSF）と他の IME の両方。通らなければ上流フックの提案に戻る。

PR 2 では [event_loop](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-window/src/event_loop.rs) の `ApplicationHandler`・`EventLoopProxy<Wake>` を使い、`gui.rs`、`host/dispatch.rs`、`session_window{,/config,/events}` の起床・待機期限・終了を一体で移す。`keyboard/*`、`session_window/{keyboard,pointer}`、`wheel_curve.rs`、`window_state.rs`、`chrome/win32.rs`、`host/{win32,compose,pointer,dropped_files,webview}`、WebView プロトコルとテストも対象。`LazttyWindow`、透明化、独自ドロップ、アイコン、IME、モニター DPI を保つ。`git grep -n 'winit' -- crates tools .github` でテストと自動操作の仮定も再確認する。

## W2 — Win32 サブクラスと UI クローム

`host/win32.rs` の `window_proc` と Rune の WndProc の両方でメッセージ順を採取する。非装飾の四辺・角の `WM_NCHITTEST`、内外のボタン解放と `WM_CAPTURECHANGED`、最大化・全画面・復元時の `SetWindowPos` と `NON_RUDE_WINDOW` を確認。未処理イベントは `DefSubclassProc` へ一度だけ渡し、破棄時に解除する。`window_state.rs` のタイトルバー・最大化ボタン・カーソル判定と上端リビール、タブサイドバーを保つ。競合したら W1 と合わせ、Win32 フックの適用スレッド・処理順・解除・再入防止を設計して合意を取るまで実装しない。

## W3 — HWND と転送

[Window](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-window/src/window.rs) は `HasWindowHandle` を実装する。Win32 handle を借り、描画・WebView2・サブクラスが同一 HWND を使うこと、閉じる際は子の参照を先に解放することを実証。Inline と Overlay の表示・クリック・削除を両方試す。

`clipboard.rs` は `Clipboard::new_for(hwnd)` と端末からの空文字時の明示的な消去を使う。`rune-transfer` の公開 API で所有 HWND・Unicode・競合時失敗・空文字消去が保てるかを `host/clipboard_test.rs` で判定する。Win32 内部実装の存在だけでは不可。満たさない場合は `clipboard-win` 維持案を提示し合意を取る。サーバーに GUI 依存を持ち込まない。Kitty D&D と OLE、`ITaskbarList3` の OSC 9;4、WebView・セッションの仕様は変えない。
