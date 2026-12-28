# CEF の画素を Rune で読み戻す

Windows x64 で [cef-rs](https://github.com/tauri-apps/cef-rs) の OSR を試す独立した検証用プログラム。laztty-render と同じ [Rune 8cde66d](https://github.com/anomalyco/rune/tree/8cde66d57930264490b291a00c7b5e5819ae954d) と crates.io の cef 158.1.1 をそのまま使う。通常のワークスペース、配布物、WebView2 の動作は変わらない。

**固定ページ限定。** この検証では Chromium の sandbox を無効にする。外部 HTML や端末出力を渡す機能は持たない。製品で使うには sandbox の起動検証、現行の CSP、文書単位のアクセス制限、外部通信・遷移の遮断が必要になる。

## 再現

MSVC、Windows SDK、CMake、Ninja と DX12 が使える環境で実行する。初回ビルドでは cef-dll-sys が CEF SDK をダウンロードして C++ ラッパーをビルドする。共有経路を検査するときは GPU が使えるデスクトップで実行する。

```powershell
Set-Location tools/cef-osr
rtk proxy cargo +stable fmt --check
rtk proxy cargo +stable clippy --release --locked -- -D warnings
rtk proxy cargo +stable run --release --locked
rtk proxy cargo +stable run --release --locked -- --shared
```

両方で終了コード 0、通常は `shared=false`、共有時は `shared=true` を確認する。異なるコールバックへのフォールバックは失敗とする。

1. 800×600 の固定 HTML を開く。CPU 経路では BGRA を `Queue::write_texture` に渡す。共有経路では Rune の DX12 デバイスで毎回 `OpenSharedHandle` を呼び、寸法と形式を確認して `texture_from_d3d12` に渡す。
2. 透明に初期化した自前のテクスチャへ、中央の 160×120 を除く四つの矩形をコピーする。上下左右の境界の内側 4 点が透明で、外側 4 点が BGRA `[51,34,17,255]` になることを確認する。
3. CEF に (200, 300) のマウス移動、押下、解放を送る。DOM がその座標でクリックを受けたときだけ背景を変える。同じ 8 点で穴の透明と外側の `[102,85,68,255]` を確認する。
4. ブラウザの終了通知を待って CEF を停止する。親プロセスが子の終了後に専用プロファイルを削除する。

[CEF の共有リソース](https://github.com/chromiumembedded/cef/blob/8900448/include/cef_render_handler.h) はコールバック内だけで使う。検証では GPU コピーと読み戻しの完了を毎回待つ。この待ち時間を含む経路をそのまま対話描画には使わない。Rune の `win_com` は公開されているがドキュメント非掲載のため、依存更新時に両経路を再検査する。

## 置換に向けた境界

- 実証したのは、単一の DX12 デバイスで CPU と共有の両方から画素を取得し、矩形に分けてコピーできること。端末の表示やクリックの振り分けはこのプログラムに含まない。
- [仮想配置の復元](../../crates/terminal-core/src/ghostty/render.rs) は現在、内部に穴があれば配置を除外する。実際の TUI で使うには、同じ原点を指すマーカーの可視区間を保持し、矛盾する原点は引き続き拒否する。[表示フレーム](../../crates/terminal-display/src/webview.rs) から各接続先へ渡し、描画と入力で一つの可視領域を参照する。旧クライアントに穴を埋めた矩形を送らない。
- 次の実機確認では、スクロール中の直前行、DPI 変更、同じ配置の再表示、SSH 再接続、GPU 消失時の再生成を含める。動いた穴の跡に前の画素が残らないことも調べる。
- Linux ではまず CPU 経路を検証し、DMA-BUF の形式・同期と Vulkan への取り込みを別に試す。Android は cef-rs の対象外。Android WebView を別の描画先とし、文書取得、可視区間、座標変換の仕様を共用する案がある。どちらもこの Windows 検証の対象外。
