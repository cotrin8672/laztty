# アーキテクチャ

## 設計の前提

Windows を最初の対象にし、HTML には OS の WebView2 Runtime を使う。CEF の同梱案はこの方針への変更で終了した。端末本体は Rust で構成し、通常のシェルと TUI が単独で快適に動くことを優先する。pi や MCP Apps との連携は公開プロトコルを使うアプリ側の用途とする。

WezTerm の個人設定は、日常操作・文字描画・ウィンドウ外観を比較する基準にする。laztty の新規タブは Ctrl+Shift+T で直接開き、作業フォルダーを引き継いで入力フォーカスを移す。起動コマンドの一覧は、利用者がランチャーを呼んだときに表示する。

| 領域 | 方針 | 現在地 |
| --- | --- | --- |
| HTML | `webview2-com`、`windows`、DirectComposition | 設定で指定した固定表示、`laztty-view` のフォーム、APC と AF_UNIX で配置する WebView を同じ HWND 内で扱う。[Surface プロトコル](protocol.md) |
| ウィンドウ・入力管理 | `winit` 0.30.13 | 通常起動は `Window` と `ApplicationHandler` を使用。生成・イベントループ・再描画要求・DPI・フォーカス・マウス捕捉・全画面の切り替えを winit に任せる |
| 合成 | wgpu/DX12、DirectComposition | 端末と WebView2 を同じ HWND に合成する。端末だけの経路はプレマルチプライドαの DXGI スワップチェーンを使う。WebView を配置したウィンドウでは端末のサーフェスと WebView の位置を同じ `Commit` に載せる。背景の透過と Desktop Acrylic を維持する |
| 文字描画 | Sugarloaf の GPU グリッド | FontLibrary で書体を選び、Swash でセル内の文字列を組版して字形を生成する。GPU グリッドがセル背景、字形アトラス、本文とステータスバーを描く。[字形生成](../crates/terminal-render/src/text.rs) |
| VT・PTY | libghostty-vt、`portable-pty`、Windows ConPTY | ペインごとに Ghostty が通常画面、代替画面、入力モードと履歴を管理する。[VT エンジン比較](vt-engines.md) |
| IPC | Windows 名前付きパイプと AF_UNIX、NDJSON、`serde` | フォームの往復には名前付きパイプを使う。HTML の登録とソケットによる配置には AF_UNIX を使う。[Surface プロトコル](protocol.md) |
| 設定 | TypeScript、`swc_ts_fast_strip`、`rquickjs` | シェル、フォント、配色、キー、起動フック、設定の再読み込み、エディター向けの型宣言。[TypeScript 設定](configuration.md) |

フォント処理、設定ファイル監視、クリップボード、URL、キー入力、履歴検索を既存クレートに任せられる範囲は、[クレート選定の調査](library-choices.md) に記録している。

winit のイベントからキー入力、マウス操作、IME の未確定文字と確定文字を受け取り、候補位置を `Window::set_ime_cursor_area` で指定する。カーソル点滅などの期限はイベントループの `WaitUntil` に渡す。PTY と設定監視のスレッドは `EventLoopProxy` で UI を起こす。

Windows 固有の処理には、ConPTY のキー情報の補完、IME の変換対象節とは独立したキャレット位置の取得、ステータスバーのドラッグ判定、タイトルバーなしフレームの寸法、複数ファイルをまとめたドロップがある。

## 1 ペインのデータの流れ

```mermaid
flowchart LR
    App[CLI / TUI] <-->|ConPTY| VT[Ghostty]
    VT -->|可視セルとカーソル| Render[Sugarloaf / wgpu]
    VT -->|出力中のアンカー| Host[Surface 管理]
    App <-->|ローカル IPC| Host
    Host <-->|配置・フォーカス・イベント| Web[WebView2]
    Render -->|端末 Visual| DComp[DirectComposition]
    Web -->|HTML Visual| DComp
    DComp --> Window[ウィンドウ]
```

各ペインは起動時に Ghostty の端末を作る。シェルと TUI への応答、文字とカーソルの描画、履歴検索、vi コピー、URL 判定がこの端末を参照する。WebView の配置は APC とソケットの両方で受け付ける。`laztty-view` のフォームも出力中のマーカーが届いた時点で同じグリッドに結び付ける。ホストは HTML をペイン内でクリップする。[WebView2 Composition Controller](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2compositioncontroller)

履歴検索は Ghostty からセルを取得し、画面ロックを解除して正規表現を照合する。vi コピーの移動は Ghostty のセルを読み、カーソルと選択範囲を同じ端末の追跡参照で保持する。[VT エンジンと端末コアの計測](vt-engines.md)

ウィンドウに複数のタブを持ち、各タブの分割ツリーと隣接ペインの検索には `kukaku` を使う。各ペインは独立した ConPTY セッションとスクロール履歴を持つ。アクティブなタブのペインだけを一つのセルグリッドに並べ、同じ HWND の Sugarloaf 描画先に表示する。タブを切り替えても元のセッションは動作を続ける。[セッションとレイアウト](../crates/session/src/mux.rs)・[表示グリッドの合成](../crates/laztty/src/host/compose.rs)

## スレッドと描画

合成ツリーは UI スレッドが所有する。PTY 読み取りと VT の解析はワーカーで実行し、表示が変わったときに UI を起こす。TypeScript 設定は起動・再読み込み時に評価する。WebView2 の Controller はメッセージループを持つ COM STA 上で作成する。[Microsoft の WebView2 スレッドモデル](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/threading-model)

端末履歴のスクロール位置は Ghostty の表示先頭行と 1 行未満の端数で表す。端数を物理ピクセルに換算し、表示先頭の手前の行をクリップ範囲まで描く。文字、セル背景、Kitty 画像、出力行に結び付いた WebView の描画位置と、ポインターの当たり判定には、その時点の表示位置を使う。

通常画面の履歴では、整数目盛りの縦ホイール入力を 1 目盛り 3 行に換算する。同じ方向の追加入力では最後に表示した位置と速度を起点に、残り距離と追加入力の合計を三次曲線で補間する。逆方向の入力では前方向の残り距離を捨てる。どちらも終点で速度はゼロになる。次の描画期限は winit に渡す。端数の目盛りと `PixelDelta`、Windows のアニメーション効果がオフの場合は、今回の移動距離を直ちに反映する。フォーカス中の WebView へのホイール転送、マウス報告を使う TUI、代替画面の矢印転送、ズームはそれぞれの経路を使う。[補間曲線](../crates/laztty/src/wheel_curve.rs) · [Windows でのスクロール検証](validation.md#ホイールの時間補間)

単発の補間時間は 78 ms、長い連続入力でも最長 85 ms。開始速度は移動距離を所要時間で割った値とし、最初の描画に移動量が集中するのを防ぐ。次のサンプル時刻は直前のサンプルから 1 リフレッシュ周期先に置く。描画や名前付きセッションの応答を待つ間もこの周期に含める。通常起動で描画サーフェスを取得できなかった場合は、そのフレームまでに適用した位置で補間を打ち切る。

Rust の `keyframe` は始点・終点・経過時間から値を求められる。ここでは描画が成功した時点の速度を次の曲線へ渡し、履歴端までの距離で速度と時間を制限する必要があるため、曲線の位置とその導関数を同じモジュールで計算する。描画とタイマーには既存の winit の経路を使う。[keyframe 1.1.1 の API](https://docs.rs/keyframe/1.1.1/keyframe/) · [Chromium の速度を使った目標更新](https://chromium.googlesource.com/chromium/src/+/HEAD/cc/animation/scroll_offset_animation_curve.cc)

## 入力、座標、寿命

- ホストの予約ショートカットを先に判定し、残りのキーと IME はフォーカス先の端末または Surface に一度だけ送る。WebView から端末へ戻る操作を常に用意し、フォーカス中の Surface を閉じた場合も同じ経路で端末へ戻す。
- 合成順はペイン背景、APC・ソケットで配置した WebView、端末セルの明示背景と文字、固定 WebView と `laztty-view` のフォーム。既定色と同じ RGB を明示したセルも、セルの下にある HTML を覆う。クリックはクリップ後のインタラクティブな矩形で判定し、手前に文字が描かれてもページ内の座標は変わらない。ドラッグ中は開始先を保持する。ポインター下の WebView がフォーカスを持つ場合に縦横のホイール入力を転送する。
- セル座標からペイン原点、スクロール量、DPI を使って物理ピクセルへ変換する。同じ変換結果から描画矩形、WebView ローカル入力座標、IME 候補位置を求める。
- 初回の HTML 要求で WebView2 Environment を初期化する。同じ信頼範囲で Environment を共有し、Surface ごとに Controller を作る。非表示時は描画を止め、必要に応じて休止し、破棄時はイベント購読と Controller を解放する。複数の HTML 部品は一つのページにまとめられる。

## TypeScript による設定

`swc_ts_fast_strip` で `.ts` ファイルを JavaScript に変換し、実行ファイルに組み込んだ QuickJS がモジュールとして実行する。`laztty` モジュールは設定値、キー登録、同期の起動・再読み込みイベントを提供し、Rust が書体、配色、装飾、背景、ステータスバーとキーの設定を検証して適用する。メインファイルと読み込み済みのローカルモジュールを監視し、再読み込みで構文エラーや設定エラーが発生した場合は直前の有効な設定を保つ。[設定ガイド](configuration.md)
