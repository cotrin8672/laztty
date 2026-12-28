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

## Linux で最初に確認すること

1. 同じ Orzma 文書を CEF と WPE に渡す。ローカル文書の表示、外部読み込みの拒否、ページごとの状態分離とプロセス終了を確認する。
2. Wayland で同じペインに文字、半透明の背景、WebView を重ねる。セルの前後、部分クリップ、ホイールの途中フレーム、リサイズ後の入力座標を確認する。
3. GPU バッファの形式・modifier、解放タイミング、GPU 非対応時の代替経路を調べる。現行の terminal-render は Windows 向けなので、Linux 側の描画 API を選ぶ時点でインポート可否を確かめる。
4. 同じ Canvas と入力で起動、CPU、メモリ、実際の画面更新を比較する。配布サイズは OS 依存パッケージとアプリ同梱分を分ける。

端末側が文書と配置、フォーカス、ポインター座標を管理し、各クライアントがブラウザ起動と画面合成を所有する。WebView2 の Visual と CEF の一時テクスチャは寿命も引き渡し方法も異なるため、共通境界を画素形式に固定しない。Orzma v2 と session_server の変更は不要。
