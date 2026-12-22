# 実装計画

## 版と互換性

| 版 | 到達点 |
| --- | --- |
| [0.5.0](releases/0.5.0.md) | Windows は従来どおり単一の laztty 実行ファイル。ワークスペース復元、起動高速化、安全修正を配布する。 |
| 0.6.0 | Windows のクライアントとサーバーを 2 本に分離する。Scoop は同一のパッケージで両方を更新する。 |
| 0.7〜0.9 | Wasm プラグイン（試験的）、Linux 対応、Android クライアント試作。この範囲内の順番は未確定。 |
| 1.0.0 | プラグイン API・通信・保存形式・CLI の互換範囲と変更手順を文書で約束できたとき。 |

1.0 より前は通信・保存形式・世代 ID の互換を保証しない。変更するときはバージョンとリリースノートで明示する。Windows 固有の世代識別と接続相手の検査は、Linux の実装に置き換えられる境界に保つ。

## 名前付きセッションの CLI

`panes`、`split`、`new-tab` は外部シェルから既存の名前付きセッションに対して実行できる。[CLI の例](../README.md#gui-を閉じても端末を残す)と[Neovim からの操作](../integrations/neovim/README.md)を参照。個別のペイン・タブを閉じる CLI と、GUI を開かずにセッションを初めて作る入口は後続の対象。

## Kitty Graphics Protocol

同梱 ConPTY からの直接転送と、ローカルペインで明示的に有効にするファイル・一時ファイル・Windows 共有メモリの転送を実装した。[画像の表示例と媒体ごとの対応状況](kitty-graphics.md)

## スクロールの時間補間

通常画面の履歴では、縦ホイールの整数目盛りを時間補間し、端数の目盛りとピクセル単位の入力を即時に反映する。[Windows での検証](validation.md#ホイールの時間補間)

同じ方向に回すと、表示済みの位置と速度を引き継ぎ、目標をさらに 3 行先へ延ばす。止めた後に長く滑らないよう、最後の入力から目標までの補間時間には短い上限を設ける。入力後に慣性で目標距離が伸びることはない。逆に回すと前方向に残っていた移動を取り消し、その時点の位置から逆へ 3 行進む。Windows のアニメーション効果をオフにすると目盛り分の移動は即座に反映される。[Chromium のスクロール目標更新](https://github.com/chromium/chromium/blob/main/cc/animation/scroll_offset_animation_curve.cc)

タッチパッドは指の変位を直接反映し、指を離した後の慣性を一度だけ適用する。Windows の rune-window は `WM_MOUSEWHEEL` を回転量に応じた `LineDelta` として渡すため、端数だけでは入力機器や慣性区間を識別できない。物理タッチパッドで実際のイベントを採取し、必要なら Chromium が使う Direct Manipulation の入力経路を試す。アプリがホイールを処理する TUI と WebView への転送も確認する。[rune-window の Windows 入力処理](https://github.com/anomalyco/rune/blob/8cde66d57930264490b291a00c7b5e5819ae954d/crates/rune-window/src/win32/event_loop.rs) · [Chromium の Windows ジェスチャー処理](https://chromium.googlesource.com/chromium/src/+/main/content/browser/renderer_host/direct_manipulation_event_handler_win.cc)

名前付きセッションでも GUI が同じ曲線を使い、行未満の変位を送る。サーバーは最新の端末モードとレイアウトを確認し、その接続の履歴位置を更新する。次のスナップショットには移動後の表示行と上端の一つ前の行が入る。

## その他の検討項目

- ワークスペース復元と旧セッションを維持する更新は [セッションサーバーの計画と担当別仕様](session-server.md) に従う。GUI 切断中の実行、複数 GUI と SSH からの接続の実装状況は [名前付きセッションの実装と検証](session-server/delivery.md#名前付きセッションの実装と検証) を参照。
- 設定 API からの Surface 操作、SSH 先からの Surface 操作、Flow 配置、他 OS の HTML バックエンド。現行の配置と SDK 互換性は [Surface プロトコル](protocol.md) を参照。
- カスタムタブバーでは、ビルド済み HTML にウィンドウごとのタブ状態と作成・切り替え・終了を公開する構成を検討する。購読はページの寿命に合わせ、開発時の再読み込みはビルド成果物を使う。[既存アプリの調査](component-configuration-survey.md)

## プラグイン構想

Lua 設定と将来の Wasm 拡張、WebView 付き TUI マネージャーの検討は [プラグイン構想](plugin-ecosystem-plan.md) を参照。
