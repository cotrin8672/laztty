# アーキテクチャ

## 設計の前提

Windows を最初の対象にし、HTML には OS の WebView2 Runtime を使う。CEF の同梱案はこの方針への変更で終了した。端末本体は Rust で構成し、通常のシェルと TUI が単独で快適に動くことを優先する。pi や MCP Apps との連携は公開プロトコルを使うアプリ側の用途とする。

WezTerm の個人設定は、日常操作・文字描画・ウィンドウ外観を比較する基準にする。laztty の新規タブは Ctrl+Shift+T で直接開き、作業フォルダーを引き継いで入力フォーカスを移す。起動コマンドの一覧は、利用者がランチャーを呼んだときに表示する。

| 領域 | 方針 | 現在地 |
| --- | --- | --- |
| HTML | `webview2-com`、`windows`、DirectComposition | 非表示 HWND への接続とページからのメッセージを検証済み |
| ウィンドウ・入力管理 | `winit` 0.30.13 | 通常起動は `Window` と `ApplicationHandler` を使用。生成・イベントループ・再描画要求・DPI・フォーカス・マウス捕捉・全画面の切り替えを winit に任せる |
| 合成 | wgpu/DX12、DirectComposition | HWND の端末 Visual にプレマルチプライドαのスワップチェーンを接続。背景の透過と Desktop Acrylic を維持 |
| 文字描画 | Sugarloaf の GPU グリッド | FontLibrary で書体を選び、Swash でセル内の文字列を組版して字形を生成する。GPU グリッドがセル背景、字形アトラス、本文とステータスバーを描く。[字形生成](../crates/terminal-render/src/text.rs) |
| VT・PTY | `alacritty_terminal`、`portable-pty`、Windows ConPTY | 履歴、色、マウス、代替画面、同期更新を扱う。Alacritty・WezTerm・Ghostty に同じ入力を渡した [VT エンジン比較](vt-engines.md) を参照 |
| IPC | Windows 名前付きパイプ、NDJSON、`interprocess` と `serde` が候補 | 通信仕様は草案 |
| 設定 | TypeScript、`swc_ts_fast_strip`、`rquickjs` | シェル、フォント、配色、キー、起動フック、設定の再読み込み、エディター向けの型宣言。[TypeScript 設定](configuration.md) |

フォント処理、設定ファイル監視、クリップボード、URL、キー入力、履歴検索を既存クレートに任せられる範囲は、[クレート選定の調査](library-choices.md) に記録している。

winit のイベントからキー入力、マウス操作、IME の未確定文字と確定文字を受け取り、候補位置を `Window::set_ime_cursor_area` で指定する。カーソル点滅などの期限はイベントループの `WaitUntil` に渡す。PTY と設定監視のスレッドは `EventLoopProxy` で UI を起こす。

Windows 固有の処理には、ConPTY のキー情報の補完、IME の変換対象節とは独立したキャレット位置の取得、ステータスバーのドラッグ判定、タイトルバーなしフレームの寸法、複数ファイルをまとめたドロップがある。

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

ウィンドウに複数のタブを持ち、各タブの分割ツリーと隣接ペインの検索には `kukaku` を使う。各ペインは独立した ConPTY セッションとスクロール履歴を持つ。アクティブなタブのペインだけを一つのセルグリッドに並べ、同じ HWND の Sugarloaf 描画先に表示する。タブを切り替えても元のセッションは動作を続ける。[セッションとレイアウト](../crates/laztty/src/host/multiplexer.rs)・[表示グリッドの合成](../crates/laztty/src/host/compose.rs)

## スレッドと描画

合成ツリーは UI スレッドが所有する。PTY 読み取りと VT の解析はワーカーで実行し、表示が変わったときに UI を起こす。TypeScript 設定は起動・再読み込み時に評価する。長時間動く拡張フックを追加する段階では UI スレッドから実行を切り離す。WebView2 の統合時には、メッセージループを持つ COM STA 上に Controller を作成する。[Microsoft の WebView2 スレッドモデル](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/threading-model)

VT の更新と入力の送信は即時に行う。ピクセルスクロールを補間する間は、端末の文字とスクロールバックに固定された HTML に同じ表示オフセットを適用する。新しい入力が来たら現在の表示位置から次の目標に進む。アニメーション完了後はイベント待ちに戻る。HTML 内の CSS・JavaScript のアニメーションは WebView2 が描画する。

## 入力、座標、寿命

- ホストの予約ショートカットを先に判定し、残りのキーと IME はフォーカス先の端末または Surface に一度だけ送る。WebView から端末へ戻る操作を常に用意し、フォーカス中の Surface を閉じた場合も同じ経路で端末へ戻す。
- マウスはクリップ後の表示矩形でヒットテストする。ドラッグ中は開始先を保持し、ホイールの送り先は配置ごとの設定に従う。フォーカス移動とポインター通知は別々に扱う。
- セル座標からペイン原点、スクロール量、DPI を使って物理ピクセルへ変換する。同じ変換結果から描画矩形、WebView ローカル入力座標、IME 候補位置を求める。
- 初回の HTML 要求で WebView2 Environment を初期化する。同じ信頼範囲で Environment を共有し、Surface ごとに Controller を作る。非表示時は描画を止め、必要に応じて休止し、破棄時はイベント購読と Controller を解放する。複数の HTML 部品は一つのページにまとめられる。

## TypeScript による設定

`swc_ts_fast_strip` で `.ts` ファイルを JavaScript に変換し、実行ファイルに組み込んだ QuickJS がモジュールとして実行する。`laztty` モジュールは設定値、キー登録、同期の起動・再読み込みイベントを提供し、Rust が書体、配色、装飾、背景、ステータスバーとキーの設定を検証して適用する。メインファイルと読み込み済みのローカルモジュールを監視し、再読み込みで構文エラーや設定エラーが発生した場合は直前の有効な設定を保つ。[設定ガイド](configuration.md)

Surface 操作とアニメーション設定は今後の対象である。アニメーションの設定案では、一括スイッチが優先し、有効時は操作ごとの指定に従う。ページ側にも Reduced Motion の希望を伝える方法を検証する。

```typescript
opt.animation = {
  enabled: true,
  max_fps: 'auto',
  scroll: { enabled: true, duration_ms: 100 },
  cursor: { enabled: false },
  pane_resize: { enabled: true, duration_ms: 150 },
  tab_switch: { enabled: false },
}
```

### カスタムタブバーの設定案

WebView2 統合では、`laztty.ts` からビルド済みのローカル HTML を指定する方式を採用します。例のパスは設定ディレクトリからの相対パスです。laztty は WebView2 に HTML とアセットを読み込み、対象ウィンドウのタブ状態と操作 API を公開します。[既存アプリの比較](component-configuration-survey.md)

```typescript
// laztty.ts
import { laztty } from 'laztty'

laztty.opt.tab_bar = './ui/dist/index.html'
```

配布済みのタブバーを使う場合は、その HTML を設定で指定します。自分で書く場合は、`ui` のプロジェクトに React や Solid などを依存関係として用意します。たとえば Vite の `vite build --watch` で TSX を保存するたびに `dist` を更新し、laztty がビルド結果を検知してタブバーの WebView2 を再読み込みします。AGS は書き手の操作感を比較する参考です。

以下の React 例では、タブバーの HTML が `#root` と TSX のエントリーを指定し、WebView2 内の `window.laztty.tabs` からタブ操作 API を取得します。`laztty/ui` は公開 API の型宣言を想定しています。

```tsx
// ui/tab-bar.tsx
import { createRoot } from 'react-dom/client'
import type { TabBarApi, TabBarState } from 'laztty/ui'

type TabBarProps = {
  state: TabBarState
  api: TabBarApi
}

function TabBar({ state, api }: TabBarProps) {
  return (
    <nav aria-label="Tabs">
      {state.tabs.map(({ id, title }) => (
        <button key={id} type="button" aria-pressed={id === state.activeTabId}
          onClick={() => api.activate(id)}>
          {title}
        </button>
      ))}
      <button type="button" aria-label="New tab" onClick={() => api.open()}>+</button>
    </nav>
  )
}

const container = document.getElementById('root')
if (!container) throw new Error('Missing tab bar root element')

const api = window.laztty.tabs
const root = createRoot(container)
const unsubscribe = api.subscribe(state => root.render(<TabBar state={state} api={api} />))
window.addEventListener('pagehide', () => {
  unsubscribe()
  root.unmount()
}, { once: true })
```

`subscribe` は初回とタブ変更時に、そのウィンドウのタブ ID・タイトル・選択中の ID を渡します。新規作成・切り替え・終了は端末ホストの操作を呼び出します。ホスト側の購読は WebView2 のページと同じ寿命にします。Solid や標準の DOM API でも、同じタブ操作 API を使えます。
