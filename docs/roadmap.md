# 実装計画

## Kitty Graphics Protocol

同梱 ConPTY からの直接転送を実装した。Windows でのファイル・一時ファイル転送の製品設定と、共有メモリ転送は今後の対象。[画像の表示例と媒体ごとの対応状況](kitty-graphics.md)

## スクロールの時間補間

通常画面の履歴では、縦ホイールの整数目盛りを時間補間し、端数の目盛りとピクセル単位の入力を即時に反映する。[Windows での検証](validation.md#ホイールの時間補間)

ブラウザに近い操作感に向けた次の試作では、連続してホイールを回したときに、現在の表示位置と移動速度を引き継いで次の目標に向かう。現行の 120 ms の曲線は目盛りが届くたびに開始し直す。終点は引き続き 1 目盛り 3 行とし、残り距離に応じて所要時間を調整する。反転時は元の方向への流れを速やかに止める。[Chromium のスクロール目標更新](https://github.com/chromium/chromium/blob/main/cc/animation/scroll_offset_animation_curve.cc)

単発・連続・途中での反転を同じモニターで比較し、入力から最初の変位までの遅延、実際に表示されたフレーム間隔、最後の入力から停止までを測る。停止後はスクロール用の再描画が止まり、文字・背景・画像・WebView が同じフレームで揃うことを確認する。

タッチパッドは指の変位を直接反映し、指を離した後の慣性を一度だけ適用する。Windows の winit 0.30.13 は `WM_MOUSEWHEEL` を回転量に応じた `LineDelta` として渡すため、端数だけでは入力機器や慣性区間を識別できない。物理タッチパッドで実際のイベントを採取し、必要なら Chromium が使う Direct Manipulation の入力経路を試す。アプリがホイールを処理する TUI と WebView への転送も確認する。[winit の Windows 入力処理](https://github.com/rust-windowing/winit/blob/v0.30.13/src/platform_impl/windows/event_loop.rs) · [Chromium の Windows ジェスチャー処理](https://chromium.googlesource.com/chromium/src/+/main/content/browser/renderer_host/direct_manipulation_event_handler_win.cc)

名前付きセッションでは、GUI が現在整数行で送信している履歴スクロールに行未満の変位を通す。補間の無効化と Reduced Motion を扱う際は、端末の移動と WebView 内のアニメーションの設定を照合する。

## その他の検討項目

- GUI 切断中の実行、複数 GUI と SSH からの接続、ワークスペース復元、旧セッションを維持する更新は [セッションサーバーの計画と担当別仕様](session-server.md) に従う。
- TypeScript からの Surface 操作、SSH 先からの Surface 操作、Flow 配置、他 OS の HTML バックエンド。現行の配置と SDK 互換性は [Surface プロトコル](protocol.md) を参照。
- カスタムタブバーでは、ビルド済み HTML にウィンドウごとのタブ状態と作成・切り替え・終了を公開する構成を検討する。購読はページの寿命に合わせ、開発時の再読み込みはビルド成果物を使う。[既存アプリの調査](component-configuration-survey.md)
