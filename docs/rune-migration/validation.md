# 移行の合否判定と証跡

[PR 一覧](README.md) · [API 差分](compatibility.md)。以下は実施予定。`8a2ba0fc` を起点に、PR 1 は直前の旧描画版、PR 2 は PR 1 統合版と比較する。dev 同期で挙動が変わったら同じベースで測り直す。事前の単体プローブは製品の通常起動試験を代替しない。

## PR ごとの最短経路

Windows MSVC、リポジトリルートで [ビルド手順](../build.md) と [品質検証](../quality.md) に従う。依存更新 PR では意図した lock 更新後に `--locked` を使用する。

```powershell
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets
cargo check --locked -p laztty
cargo check --locked -p laztty --no-default-features --features client --bin laztty
cargo check --locked -p laztty --no-default-features --features server-bin --bin laztty-server
cargo test --locked -p laztty-render
cargo test --locked -p laztty --test output_wake_loom
cargo test --locked -p laztty-geometry --lib surface::tests
cargo test --locked -p laztty --lib session_window::surfaces::layout::projection_tests
cargo test --locked -p laztty --bin laztty host::pointer::input::routing
cargo test --locked -p laztty --lib gui::message_hook_tests
cargo test --locked -p laztty --lib keyboard::ime::tests
cargo test --locked -p laztty --lib session_window::keyboard::tests::skip_marker
cargo test --locked -p laztty --lib keyboard::tests::skipped_translation
cargo tree --locked -p laztty --no-default-features --features client -e normal,build
cargo tree --locked -p laztty --no-default-features --features server-bin -e normal,build
```

- 両 PR：比較対象と同じ GPU とフォントで下表の関連行を実行。テストフィルターの一致 0 件、実 adapter 不明、キャプチャ欠落は合格に数えない。
- 事前確認：外部プロジェクトの manifest、lock の Rune SHA、Windows SDK、実行コマンド、G1–G3 ごとの成功画像または最初の診断を残す。W1 は `TranslateMessage` 前後のイベント列を記録。未解決なら該当切替 PR を止める。
- 両 PR：`cargo tree --locked -e features -p laztty-render` と `cargo metadata --locked --format-version 1` も保存。PR 1 で旧 GPU・Parley 直接依存とパッチ、PR 2 で `winit` 依存とパッチが消えていること。`wgpu`、`wgpu-hal`、`naga`、`parley_engine`、`winit` が残れば逆依存を調べ、別用途の推移依存と製品経路を区別する。サーバーには `laztty-render`・Rune 系・WebView2・ウィンドウ系を入れない。CI の分離検査も通す。
- 自動試験の追加分：`gui::message_hook_tests`（非 F4 の SYSKEYDOWN、拡張キー、scan=0 の MapVirtualKey、フック解除・WebView 素通し）、`keyboard::ime::tests`（8 件上限・30 秒失効・bypass 条件）、`skip_marker_consumption_keeps_webview_and_synthetic_rules`（合成・フォーカス境界）を実行する。実 IME と E2E の証跡は Ready 前に下記の実機実行で記録する。
- 最終検証：新規チェックアウトで `--locked` ビルド、`check`、配布 ZIP、Scoop manifest、同梱 DLL、ライセンスを確認。試験専用 exe の成功を出荷版の証跡にしない。

`cargo metadata --locked --format-version 1` の `packages` で PR 1 は `wgpu`・`wgpu-hal`・`naga`、PR 2 は加えて `winit` が全件ゼロであること。残存理由の説明だけでは合格にしない。カバレッジ・認知的複雑度・cargo-mutants は同条件のベースと品質サマリーを比較し、新しい未検出の退行を調べる。

### Windows E2E 必須セット

`tools/` 以下の各スクリプトの `--help` と現行 CI で引数・必要シェル・成果物を確認する。自動化がキーボードやクリップボードを使うため専用デスクトップで直列に実行する。

- 両 PR：`check_windows_native.py`、`check_orzma_apc_windows.py`、`check_session_e2e.py`、`check_ime.py`。
- PR 1 追加：`check_terminal_motion_windows.py`、`check_colors.py`。
- PR 2 追加：`check_shell_ime_windows.py`、`check_kitty_keyboard_windows.py`、`check_edit_keys_windows.py`、`check_drop_windows.py`、`check_resize_windows.py`、`check_snap_windows.py`、`check_zoom_windows.py`。`WM_KEYDOWN`・`WM_SYSKEYDOWN`・`WM_CHAR`・`WM_UNICHAR` の順序と重複を旧版と比較する。

## 実ウィンドウと GPU

```powershell
cargo test --locked --release -p laztty-render --lib --features gpu-audit -- --ignored --test-threads=1
uv run --script tools/check_kitty_keyboard_windows.py
python tools/check_orzma_apc_windows.py <laztty.exe> <出力先> --unicode
uv run tools/check_distribution_desktop.py target/package/laztty-windows-x64.zip --manifest target/package/laztty.json
```

`<...>` は対象の実パスに置換し、各ツールが起動した exe の SHA-256 を照合する。[グリフ監査](../glyph-audit.md)・[描画試験](../rendering.md)・[実機検証](../validation.md)を参照。

| 対象 | 操作 | 合格条件 |
|---|---|---|
| G1 文字 | 同じフォントで通常・太字、全角・結合・絵文字・旗・罫線、合字上のカーソル移動 | セル境界、基準線、背景、選択、カーソル幅、フッター端を比較。新しい欠落・隣セル侵入なし。差のあるグリフ ID と画像を残し、期待値だけを書き換えない。 |
| G2 画像・chrome | 単一／分割、半透明、Kitty 画像の 3 層、ペインカード、ズーム・別 DPI モニターへ移動 | 画像外の既定背景も含め色と alpha が一致。行列数不変でもセル物理寸法が Ghostty に反映され、カード外に漏れない。 |
| G3 提示 | 連続リサイズ、最小化・復帰、WebView 追加・削除・再追加、デバイス再作成 | 古い寸法の提示・片面だけの更新・黒画面なし。再作成後も最新サイズと Visual 順序を保持。 |
| G3 WARP | `warp_copies_the_complete_foreground_and_background_to_distinct_swapchains` と `warp_timeout_defers_present_and_resize_until_the_same_queue_recovers` を実行 | 前景・背景別の 79×53 全画素一致。現在の自動試験は初回 WARP フレームのタイムアウト 0 経路で非ブロックを確認し、待機中に 2 回 resize して解除後に同じ device・最新寸法へ復帰する。通常フレームの 5 秒上限は遅延させた非初回 WARP スワップチェーンで別途確認する。喪失時のみ再作成。 |
| G3 共移動 | 履歴端を避け左右分割。入力前に連続 2 枚一致、`WM_MOUSEWHEEL` を +120 と −120 各 1 回。実 GPU と WARP を別採取 | 各方向で異なる中間位置を複数採取。同一フレームの文字・背景・画像・WebView の変位が一致し、静止ペインと分割線は全フレーム不変。停止距離は物理セル高の 3 倍。終点だけでは不可。 |
| WebView2 | Orzma v2 で登録・配置・部分スクロール・重なり・クリック・削除。ローカルと SSH 共有で同じ APC | 表示セルと DOM クリック先が一致。削除後に入力を奪わない。ループバックと別 PC は区別。 |
| W1 入力 | 日本語 IME オン／オフで leader → キー、キャンセル、期限切れ、フォーカス移動、通常変換確定、AltGr・修飾・Kitty キー | leader 待ちの対象キーは一度だけ dispatch、余分な変換文字なし。通常入力は欠落・重複なし。合成済み `WM_IME_CHAR` の自動試験だけでなく実 IME で確認。 |
| ウィンドウ | 休止中の PTY 出力・設定再読込、分割ドラッグ、ファイルドロップ、最小化、終了直前の通知 | 出力・タイマーが次の入力なしに反映される。待機時の空回り、二重ドロップ、終了ハングなし。再接続時も起動前のセッションを維持。 |

## 記録と判断

各 PR に `laztty SHA / Rune SHA / features / exe・ZIP hash / ConPTY / OS・GPU・driver / DPI・フォント・セル寸法 / 操作 / 期待・実測 / 証跡 / 未確認` を記す。WARP 強制版は通常版と分ける。失敗時は最初に差が出たフレーム・入力列と直前の合格 SHA を残す。

性能は [既存条件](../rendering.md) に合わせて release、同一機、旧→新→新→旧、各 10 フレームのウォームアップ後 100 フレームで中央値・p95 を比較。初回描画、スクロール、アイドル CPU、WARP の待機は別記。ビルドは cold と warm を分け、ZIP サイズとともに測る。依存削減だけで高速化と判断しない。再現する退行や機能差があれば原因と受容判断が付くまで該当 PR は draft のままにする。
