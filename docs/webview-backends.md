# Orzma の埋め込みブラウザ候補

## 推奨

Windows 単体で起動・配布サイズ・CPU を重視するなら、既存の WebView2 CompositionController を比較基準として残す価値が高い。Windows と Linux で同じ Chromium の版、文書の制御、描画と入力の実装を共有したい場合は、今回の CEF 実装を継続する。Linux で別エンジンを許容できるなら WPE WebKit を比較対象にする。今回の PR は引き続き Windows で CEF を使う。Android は独立クライアントの [android.webkit.WebView](https://developer.android.com/reference/android/webkit/WebView) で個別に検証できる。

性能の実測は [Windows の WebView2 と CEF](cef.md) に限る。Linux のレンダラーや他のエンジンでの動作・性能、フォーク無しでの全機能の成立は未確認。

## 合成経路で選ぶ

| 候補 | 上流の機能 | laztty での判断 |
| --- | --- | --- |
| [WebView2](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2compositioncontroller?view=webview2-1.0.3650.58) | RootVisualTarget に DirectComposition の Visual を渡してブラウザのツリーを接続できる | 5edf3212 の webview.rs で SetRootVisualTarget を使用済み。アプリが各フレームを受け取ってコピーする必要がなく、配布時に CEF 一式を同梱する負担も省ける。Linux は別実装になる |
| [cef-rs](https://github.com/tauri-apps/cef-rs) / [CEF 158](https://cef-builds.spotifycdn.com/docs/158.0/classCefRenderHandler.html) | OnAcceleratedPaint は Windows で共有ハンドル、Linux でネイティブバッファを渡す。フレームのリソースはコールバック中だけ有効 | 上流のまま実装済み。別の Rust バインディングや C++ に替えても同じ寿命制約が残る。Linux 向けにはバッファ取り込み、同期、サンドボックス起動と配布が必要 |
| [WPE WebKit](https://wpewebkit.org/about/architecture.html) | WPEPlatform でウィジェットを介さず Linux の DMA-BUF または共有メモリを受け取れる。[プラットフォーム層の Rust バインディング](https://docs.rs/crate/wpe-platform/2.54.3) がある | Linux の対抗候補。入力、バッファの返却と同期、WebKit の通信制御を組み込む必要がある。CEF との DOM 差も検査する |
| [scrying / wgpu-scry](https://github.com/merely-made/wgpu-scry) | 0.9.0 の説明では Linux に WPE → DMA-BUF → Vulkan の実装例、Windows に WebView2 → Windows Graphics Capture の経路がある | Linux PoC の参考にする。WPE は作成時に寸法固定。Windows では既存の直接合成に新たなキャプチャを加える。現行の rune-gpu と wgpu の接続も必要 |
| [Wry](https://docs.rs/wry/latest/src/wry/lib.rs.html) | Windows は WebView2、Linux は WebKitGTK。Linux の build_as_child は X11 用で、Wayland は GTK の組み込みを使う | 通常の子ウィンドウではセルの下と上を切り替える描画順や端数スクロールを満たせない。既存の DComp 合成と同等の接続を個別に確認する必要がある |
| [Servo](https://doc.servo.org/servo/struct.OffscreenRenderingContext.html) | Rust からオフスクリーン描画と OpenGL テクスチャを扱える | 長期候補。D3D11 との接続、Canvas、SVG、編集、フォーカス、隔離を検証してから判断する |
| [Ultralight](https://docs.ultralig.ht/docs/using-a-custom-gpudriver) | GPUDriver の描画コマンドをアプリの GPU に統合可能 | 独自の描画実装と [利用条件](https://ultralig.ht/pricing) の確認が必要。配布量と互換性を実測するまで採用は保留 |
| [Qt WebEngine](https://doc.qt.io/qt-6.8/qtwebengine-overview.html) | Chromium と Qt Quick のシーングラフを利用 | 既存のウィンドウ・合成処理に Qt のイベントループと配布を追加する負担が大きい |

## 軽量エンジンで同じ文書を動かせるか

CEF のバインディングを変更しても Chromium は残る。ここではエンジンそのものを変更する場合を比較した。サイズは x64 の非圧縮ファイルの合計。メモリ使用量・CPU・起動時間の比較には使えない。

| 候補 | Windows | Linux | 集計範囲 |
| --- | ---: | ---: | --- |
| 今回の CEF | 424.6 MiB | 未計測 | ホストを含む配布用 237 ファイル |
| [Ultralight Free 2.0.0-beta.3](https://ultralig.ht/download) | 60.6 MiB | 59.9 MiB | 公式 SDK の bin 内 4 ライブラリと resources 2 ファイル。自前ホストを除く |
| [Sciter.JS d1e8836](https://gitlab.com/c-smile/sciter-js-sdk/-/tree/d1e8836aa612f99a5084d57507963c79e3b02f63/bin) | 18.7 MiB | 24.2 MiB | sciter.dll / libsciter.so 単体。ホストや追加モジュールを除く |

### Ultralight の互換性試験

公式配布の SHA-256 を照合し、Windows の SDK で C API を別プロセスから直接呼び出した。800 × 500 のソフトウェア描画で、リポジトリ内の試験用 HTML を ulViewLoadHTML に渡した。ユーザー文書は実行していない。

- bench_orzma_animation_windows.py の Canvas をクリックすると、画素に埋め込まれたフレーム番号は 6 から 24 更新後に 30 へ進んだ。
- check_orzma_apc_windows.py のページにマウスイベントと文字列 jzjk のキーイベントを送った。クリック後に背景が紫、入力後に青になった。後者は input イベントの isTrusted と完全な値が必要。
- check_cef_host.py の矩形 SVG をインライン表示し、BGRA 332211ff を確認した。別の HTML で WebRTC と WebTransport の API 非公開を示す 665544ff も得た。

これは描画と DOM 入力だけの試験。実際の APC、ネイティブキーの変換、IME、GPU 合成、SVG 専用 MIME、通信遮断、複数ページの隔離、Linux は未検証。Ultralight はベンダーが保守する [WebKit 派生エンジン](https://ultralig.ht/)。[Free 版は 60 FPS 上限で JS JIT なし](https://ultralig.ht/pricing)。[通信フィルター](https://ultralig.ht/docs/2.0/downloads-and-network-control) は Free 版で呼ばれず、上位版でも同期 XHR や file: は対象外。未信頼の文書を受け取る前に、ネットワークやローカルファイルへのアクセスを別プロセスで制限し、実際のアクセス試験で検証する必要がある。

### ほかの小型候補

- [Sciter.JS](https://docs.sciter.com/docs/intro/) は QuickJS と独自の DOM / CSS 実装。最小サイズを狙う次の試験候補。標準の Canvas、編集イベント、CSS 互換、権限制限と [配布条件](https://sciter.com/prices/) の確認が先になる。実機試験は未実施。
- [Servo](https://servo.org/blog/2026/08/31/july-in-servo/) は Canvas と SVG の実装がある。Rust で組み込めるオープンソース候補として比較する。ブラウザの圧縮 ZIP は組み込み時の配布サイズと比較できない。
- [Blitz の実験的な JS 層](https://github.com/DioxusLabs/blitz/tree/5a130bcb418d6d51215196f982bf7b26a73d4512/packages/blitz-vibey-script/src) は Boa を使う。調査した版には本試験で使う Canvas 2D の getContext と fillRect が見当たらない。[litehtml](https://github.com/litehtml/litehtml) 単体も動的ページの代替には足りず、[Lightpanda](https://lightpanda.io/docs/core-concepts/architecture-overview) は画面を描画しない。
- 静的 SVG 限定なら、既存依存の [rune-svg](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-svg/src/lib.rs) の描画機能や [resvg](https://github.com/linebender/resvg) が候補。リソース参照と計算量を制限し、対話型 SVG を自動で静止画に変換しない。

## Linux で最初に確認すること

1. 同じ Orzma 文書を CEF と WPE に渡す。ローカル文書の表示、外部読み込みの拒否、ページごとの状態分離とプロセス終了を確認する。
2. Wayland で同じペインに文字、半透明の背景、WebView を重ねる。セルの前後、部分クリップ、ホイールの途中フレーム、リサイズ後の入力座標を確認する。
3. GPU バッファの形式・modifier、解放タイミング、GPU 非対応時の代替経路を調べる。現行の terminal-render は Windows 向けなので、Linux 側の描画 API を選ぶ時点でインポート可否を確かめる。
4. 同じ Canvas と入力で起動、CPU、メモリ、実際の画面更新を比較する。配布サイズは OS 依存パッケージとアプリ同梱分を分ける。

端末側が文書と配置、フォーカス、ポインター座標を管理し、各クライアントがブラウザ起動と画面合成を所有する。WebView2 の Visual と CEF の一時テクスチャは寿命も引き渡し方法も異なるため、共通境界を画素形式に固定しない。Orzma v2 と session_server の変更は不要。
