# アーキテクチャ

## 設計の前提

Windows を最初の対象にし、HTML には OS の WebView2 Runtime を使う。CEF の同梱案はこの方針への変更で終了した。端末本体は Rust で構成し、通常のシェルと TUI が単独で快適に動くことを優先する。pi や MCP Apps との連携は公開プロトコルを使うアプリ側の用途とする。

WezTerm の個人設定は、日常操作・文字描画・ウィンドウ外観を比較する基準にする。laztty の新規タブは 設定したキーで開き、作業フォルダーを引き継いで入力フォーカスを移す。起動コマンドの一覧は、利用者がランチャーを呼んだときに表示する。

通常起動も名前付きセッションも、**プロセスは分離済み、配布する exe は 1 本**。同じ `laztty.exe` が[起動引数](../crates/laztty/src/main.rs)に応じて GUI とサーバーを別プロセスで動かす。[通常起動](../crates/laztty/src/session_cli.rs)はローカルのサーバーに自動セッションの作成を要求する。[別 exe にするための設計案](session-server/runtime-roles.md) は未実装。

| 領域 | 方針 | 現在地 |
| --- | --- | --- |
| HTML | `webview2-com`、`windows`、DirectComposition | Orzma v2 の WebView を同じ HWND 内で扱う。[Surface プロトコル](protocol.md) |
| ウィンドウ・入力管理 | `winit` 0.30.13 | 通常起動は `Window` と `ApplicationHandler` を使用。生成・イベントループ・再描画要求・DPI・フォーカス・マウス捕捉・全画面の切り替えを winit に任せる |
| 合成 | Rune DX12、DirectComposition | 端末と WebView2 を同じ HWND に合成する。端末だけの経路はプレマルチプライドαの DXGI スワップチェーンを使う。WebView を配置したウィンドウでは端末のサーフェスと WebView の位置を同じ `Commit` に載せる。背景の透過と Desktop Acrylic を維持する |
| 文字描画 | Rune の端末グリッド | Ghostty のセルを Rune の行に変換し、本文・カーソル・サイドバーとホバータイトルバーを既存の DirectComposition 描画先に合成する。[描画](../crates/terminal-render/src/frame_render.rs) |
| 幾何・レイアウト | `laztty-geometry` | グリッド座標、Surface 配置・クリップ、ペインカード余白、スクロール補間曲線などの OS・GPU 非依存の幾何計算をまとめる。[幾何](../crates/window-geometry/src/lib.rs) |
| VT・PTY | libghostty-vt、`portable-pty`、Windows ConPTY | ペインごとに Ghostty が通常画面、代替画面、入力モードと履歴を管理する。[VT エンジン比較](vt-engines.md) |
| セッションの IPC | 名前付きパイプ、SSH ブリッジ | 接続時は JSON。双方の対応に応じて CBOR やセル差分を使う。[接続処理](../crates/laztty/src/session_client.rs) |
| ペイン内の WebView | Orzma v2 APC | 端末出力から文書と配置を管理する。操作はページ内で完結する。[プロトコル](protocol.md) |
| 設定 | TypeScript（`rune-psychoscript`） | ファイルを評価して共通の設定に変換し、CLI の上書きと再読み込みを適用。[設定ガイド](../guide/docs/customize/config.md) |

フォント処理、設定ファイル監視、クリップボード、URL、キー入力、履歴検索を既存クレートに任せられる範囲は、[クレート選定の調査](library-choices.md) に記録している。

winit のイベントからキー入力、マウス操作、IME の未確定文字と確定文字を受け取り、候補位置を `Window::set_ime_cursor_area` で指定する。カーソル点滅などの期限はイベントループの `WaitUntil` に渡す。PTY の出力はサーバーが処理し、接続中の GUI に表示の更新を通知する。

Windows 固有の処理には、ConPTY のキー情報の補完、IME の変換対象節とは独立したキャレット位置の取得、ホバータイトルバーのドラッグ判定、タイトルバーなしフレームの寸法、複数ファイルをまとめたドロップがある。

## 1 ペインのデータの流れ

```mermaid
flowchart LR
    App[CLI / TUI] <-->|ConPTY| VT[Ghostty]
    subgraph Server[セッションサーバー]
        VT -->|画面・履歴| Session[セッション]
        VT -->|APC の文書・配置| Surface[Orzma v2]
        Surface <--> Session
    end
    Session <-->|セッション接続| Client[表示状態・入力]
    subgraph GUI[接続ごとの GUI]
        Client -->|表示セル・カーソル| Render[Rune / DX12]
        Client <-->|配置・資産| Web[WebView2]
        Render --> DComp[DirectComposition]
        Web --> DComp
        DComp --> Window[ウィンドウ]
    end
```

サーバーはペインごとに Ghostty の端末を持ち、シェルや TUI への応答と画面の更新を処理する。GUI は受信した表示状態を描画する。ペインの端末出力に含まれる Orzma v2 APC が文書と配置を決める。[登録と配置はサーバー](../crates/laztty/src/session_server/surface.rs)、[ページとクリップは各 GUI](../crates/laztty/src/session_window/surfaces.rs) が管理する。GUI を接続し直すとページは再生成され、未送信の入力は引き継がれない。[WebView2 Composition Controller](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2compositioncontroller)

履歴検索は Ghostty からセルを取得し、画面ロックを解除して正規表現を照合する。vi コピーの移動は Ghostty のセルを読み、カーソルと選択範囲を同じ端末の追跡参照で保持する。[VT エンジンと端末コアの計測](vt-engines.md)

ウィンドウに複数のタブを持ち、各タブの分割ツリーと隣接ペインの検索には `kukaku` を使う。各ペインは独立した ConPTY セッションとスクロール履歴を持つ。アクティブなタブのペインだけを一つのセルグリッドに並べ、同じ HWND の Rune 描画先に表示する。タブを切り替えても元のセッションは動作を続ける。[セッションとレイアウト](../crates/session/src/mux.rs)・[表示グリッドの合成](../crates/laztty/src/host/compose.rs)

## スレッドと描画

合成ツリーは UI スレッドが所有する。PTY 読み取りと VT の解析はワーカーで実行し、表示が変わったときに UI を起こす。TypeScript 設定は起動・再読み込み時に評価する。WebView2 の Controller はメッセージループを持つ COM STA 上で作成する。[Microsoft の WebView2 スレッドモデル](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/threading-model)

端末履歴のスクロール位置は Ghostty の表示先頭行と 1 行未満の端数で表す。端数を物理ピクセルに換算し、表示先頭の手前の行をクリップ範囲まで描く。文字、セル背景、Kitty 画像、出力行に結び付いた WebView の描画位置と、ポインターの当たり判定には、その時点の表示位置を使う。

通常画面の履歴では、整数目盛りの縦ホイール入力を 1 目盛り 3 行に換算する。表示位置は臨界減衰ばねで目標位置へ近づき、目盛りの入力は目標位置だけを動かす。同じ方向の追加入力では最後にサンプルした位置・速度・次の描画期限を引き継ぎ、残り距離に追加入力を足す。一定の速さで回すと一定の速さで流れ、目盛りの合間で止まらない。逆方向の入力では前方向の残り距離を捨てる。次の描画期限は winit に渡す。端数の目盛りと `PixelDelta`、Windows のアニメーション効果がオフの場合は、今回の移動距離を直ちに反映する。フォーカス中の WebView へのホイール転送、マウス報告を使う TUI、代替画面の矢印転送、ズームはそれぞれの経路を使う。[補間のばね](../crates/window-geometry/src/wheel_curve.rs) · [Windows でのスクロール検証](validation.md#ホイールの時間補間)

ばねの時定数は 25 ms。静止状態からは「残り距離 ÷ 時定数」の半分の速さで動き出し、最初のフレームが最も速く、その後は滑らかに減速する。残りが 0.01 行未満になると目標位置に着地する（1 目盛りなら約 190 ms）。経過時間に対してばねの式を厳密に解くので、サンプルの間隔によらず同じ時刻には同じ位置になる。端で目標が縮んだときは速度を「残り距離 ÷ 時定数」までに抑え、行き過ぎない。方式は [Tern の `WheelScroll`](https://github.com/stencil-hq/tern/blob/main/lib/ui/src/wheel_scroll.rs)（MIT）に倣い、行単位で独自に実装した。次のサンプル時刻は直前のサンプルから 1 リフレッシュ周期先に置く。描画や名前付きセッションの応答を待つ間もこの周期に含める。通常起動で描画サーフェスを取得できなかった場合は、そのフレームまでに適用した位置で補間を打ち切る。

Rust の `keyframe` は始点・終点・経過時間から値を求められる。ここでは描画が成功した時点の速度を次の曲線へ渡し、履歴端までの距離で速度と時間を制限する必要があるため、曲線の位置とその導関数を同じモジュールで計算する。描画とタイマーには既存の winit の経路を使う。[keyframe 1.1.1 の API](https://docs.rs/keyframe/1.1.1/keyframe/) · [Chromium の速度を使った目標更新](https://chromium.googlesource.com/chromium/src/+/HEAD/cc/animation/scroll_offset_animation_curve.cc)

## 入力、座標、寿命

- ホストの予約ショートカットを先に判定し、残りのキーと IME はフォーカス先の端末または Surface に一度だけ送る。WebView から端末へ戻る操作を常に用意し、フォーカス中の Surface を閉じた場合も同じ経路で端末へ戻す。
- 合成順はペイン背景、inline の WebView、端末セルの明示背景と文字、overlay の WebView。既定色と同じ RGB を明示したセルも、セルの下にある HTML を覆う。クリックはクリップ後のインタラクティブな矩形で判定し、手前に文字が描かれてもページ内の座標は変わらない。ドラッグ中は開始先を保持する。ポインター下の WebView がフォーカスを持つ場合に縦横のホイール入力を転送する。
- セル座標からペイン原点、スクロール量、DPI を使って物理ピクセルへ変換する。同じ変換結果から描画矩形、WebView ローカル入力座標、IME 候補位置を求める。
- 初回の HTML 要求で WebView2 Environment を初期化する。同じ信頼範囲で Environment を共有し、Surface ごとに Controller を作る。非表示時は描画を止め、必要に応じて休止し、破棄時はイベント購読と Controller を解放する。複数の HTML 部品は一つのページにまとめられる。

## TypeScript 設定

設定値は `rune-psychoscript` で TypeScript を評価し、Serde でホストの設定型に変換する。設定ファイルは `.ts`/`.tsx` で、相対 import を設定フォルダー内に限って解決する。[設定 API](../guide/docs/customize/config.md)
