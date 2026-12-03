# アーキテクチャ

## 設計の前提

Windows を最初の対象にし、HTML には OS の WebView2 Runtime を使う。CEF の同梱案はこの方針への変更で終了した。端末本体は Rust で構成し、通常のシェルと TUI が単独で快適に動くことを優先する。pi や MCP Apps との連携は公開プロトコルを使うアプリ側の用途とする。

| 領域 | 方針 | 現在地 |
| --- | --- | --- |
| HTML | `webview2-com`、`windows`、DirectComposition | 非表示 HWND への接続とページからのメッセージを検証済み |
| ウィンドウ・描画 | Win32 HWND、wgpu/DX12、DirectComposition | 端末 Visual にプレマルチプライドαのスワップチェーンを接続。背景の透過と Desktop Acrylic を維持 |
| 文字描画 | Sugarloaf の GPU グリッド | セル背景、グリフのアトラス、本文とステータスバーの描画を担当。字形生成には FreeType と Windows のフォント機能を使う。[描画方式](rendering.md) |
| VT・PTY | `alacritty_terminal`、`portable-pty`、Windows ConPTY | 公開クレートで単一ペインを構成。履歴、色、マウス、代替画面、同期更新を扱う。APC の通過とアンカー統合は後続 |
| IPC | Windows 名前付きパイプ、NDJSON、`interprocess` と `serde` が候補 | 通信仕様は草案 |
| 設定 | Lua 5.4 と `mlua` | シェル、フォント、配色、キー、起動フック、設定の再読み込み、LuaLS の型定義を実装。[Lua 設定](configuration.md) |

## 1 ペインのデータの流れ

```mermaid
flowchart LR
    App[CLI / TUI] <-->|ConPTY| VT[VT エンジン]
    VT -->|可視セルとカーソル| Render[Sugarloaf / wgpu]
    VT -->|出力中のアンカー| Host[Surface 管理]
    App <-->|ローカル IPC| Host
    Host <-->|配置・フォーカス・イベント| Web[WebView2]
    Render -->|端末 Visual| DComp[DirectComposition]
    Web -->|HTML Visual| DComp
    DComp --> Window[ウィンドウ]
```

端末コアがセル、カーソル、スクロール履歴を持ち、ホストが選択範囲を持つ。現在は可視グリッドをスナップショットして端末 Visual に描く。図の Surface 管理、IPC、HTML 層は次段階の設計である。Surface のセル矩形をペインの表示領域でクリップし、同じルート下に HTML の Visual を重ねる。二つの Visual のフレーム同期とフォーカス移動は可視状態で検証する。[WebView2 Composition Controller](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2compositioncontroller)

ウィンドウはワークスペース内のタブを表示し、タブは分割ペインを持つ。ペインが参照する PTY セッションの寿命は表示ツリーから切り離す。最初は 1 ウィンドウ・1 ペインで検証し、後からタブ、分割、ワークスペースを載せる。

## スレッドと描画

合成ツリーは UI スレッドが所有する。PTY 読み取りと VT の解析はワーカーで実行し、表示が変わったときに UI を起こす。Lua 設定は起動・再読み込み時に評価する。長時間動く拡張フックを追加する段階では UI スレッドから実行を切り離す。WebView2 の統合時には、メッセージループを持つ COM STA 上に Controller を作成する。[Microsoft の WebView2 スレッドモデル](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/threading-model)

VT の更新と入力の送信は即時に行う。ピクセルスクロールを補間する間は、端末の文字とスクロールバックに固定された HTML に同じ表示オフセットを適用する。新しい入力が来たら現在の表示位置から次の目標に進む。アニメーション完了後はイベント待ちに戻る。HTML 内の CSS・JavaScript のアニメーションは WebView2 が描画する。

## 入力、座標、寿命

- ホストの予約ショートカットを先に判定し、残りのキーと IME はフォーカス先の端末または Surface に一度だけ送る。WebView から端末へ戻る操作を常に用意し、フォーカス中の Surface を閉じた場合も同じ経路で端末へ戻す。
- マウスはクリップ後の表示矩形でヒットテストする。ドラッグ中は開始先を保持し、ホイールの送り先は配置ごとの設定に従う。フォーカス移動とポインター通知は別々に扱う。
- セル座標からペイン原点、スクロール量、DPI を使って物理ピクセルへ変換する。同じ変換結果から描画矩形、WebView ローカル入力座標、IME 候補位置を求める。
- 初回の HTML 要求で WebView2 Environment を初期化する。同じ信頼範囲で Environment を共有し、Surface ごとに Controller を作る。非表示時は描画を止め、必要に応じて休止し、破棄時はイベント購読と Controller を解放する。複数の HTML 部品は一つのページにまとめられる。

## Lua による設定

WezTerm に近い設定自由度を目標にする。現在はシェル、フォント・配色、キー割当、装飾と背景を設定できる。メインファイルの変更を監視し、構文・設定エラー時は直前の有効な設定を保つ。検証済みの API と LuaLS 型情報は [設定ガイド](configuration.md) にまとめた。Leader、キーテーブル、Surface 操作、アニメーション設定は今後の対象。[WezTerm の設定](https://wezterm.org/config/files.html) · [mlua](https://github.com/mlua-rs/mlua)

次は将来の設定例。アニメーションの一括スイッチが優先し、有効時は操作ごとの指定に従う。ページ側にも Reduced Motion の希望を伝える方法を検証する。

```lua
return {
  default_prog = { "nu" },
  animation = {
    enabled = true,
    max_fps = "auto",
    scroll = { enabled = true, duration_ms = 100 },
    cursor = { enabled = false },
    pane_resize = { enabled = true, duration_ms = 150 },
    tab_switch = { enabled = false },
  },
}
```
