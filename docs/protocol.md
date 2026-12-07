# Surface プロトコル草案

対象は、laztty のローカルペインで動く CLI・TUI と、そこで開いた HTML。

## laztty-view のフォーム往復

`laztty-view` は laztty 内のシェルから実行する。呼び出し元の出力に新しい行を確保し、そこからローカル HTML を表示する。HTML の相対パスは呼び出し元シェルの作業フォルダーが基準。

```powershell
laztty-view --cols 36 --rows 8 .\examples\webview-form.html
```

`--cols` と `--rows` は正のセル数で、既定値はそれぞれ 40 と 8。出力が増えるとフォームも上へ流れる。フォームを開いたままスクロール履歴を戻すと同じ出力行に再表示される。

ページは `window.chrome.webview.postMessage()` で JSON に変換できる値を送る。フォーム例では `{ text: field.value }` を送る。最初の値を受け取ると、コマンドはその値を UTF-8 の JSON 1 行として標準出力に書く。フォームが閉じ、フォーカスは端末へ戻る。失敗時は標準エラーへ理由を書き、終了コードは非 0 になる。[WebView2 の JavaScript API](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/javascript/webview#postmessagemessage) · [起動例](../README.md#cli-からフォームを開いて-json-を受け取る)

### 配置の順序

ホストは認証済みの名前付きパイプに、ペイン内で一度だけ使える配置用チケットを返す。CLI は `CONOUT$` に `OSC 633;P;LazttyInline=<ticket> ST` とフォーム用の空行を書き、ホストはマーカーを処理した時点のカーソル位置を Ghostty のグリッドに結び付ける。フォームの JSON は標準出力をリダイレクトしてもそのまま受け取れる。[実ウィンドウでの検証](validation.md#cli-フォームのインライン表示)

## オブジェクトと所有者

複数回の通信や履歴への配置に向けて、以下のオブジェクト、操作、フィールド、エラーを検討する。通信経路の分担は orzma を参考にする。[orzma のプロトコル](https://not-elm.github.io/orzma/protocol-reference.html)

| オブジェクト | 内容と寿命 |
| --- | --- |
| Resource | 接続が登録した HTML・CSS・JS。複数の Surface が再利用できる |
| Surface | 一つの Resource から生成した、独立した DOM と実行状態を持つ WebView |
| Placement | 一つの Surface が占めるペイン内のセル矩形。初期仕様では同時に一つ |

ペインの子プロセスに接続先とペイン単位の認証情報を渡す。ホストは名前付きパイプの接続元を現在のユーザーに制限し、認証済み接続の所有する ID に操作を限定する。HTML には自身の Surface 用のイベントを公開する。パイプへの接続情報やホストのコマンド実行機能はページへ渡さない。ページ遷移では送信元を再評価し、切断時は接続の Placement、Surface、未参照 Resource を回収する。

## 最小の往復

1. CLI がローカル IPC 上の `hello` で認証とバージョン確認を行う。以降は UTF-8 の JSON を 1 行 1 メッセージで送る。応答は要求の `id` を返す。
2. `resource.register` で HTML を登録し、返された Resource ID で `surface.create` を呼ぶ。ホストが Surface ID と世代番号を割り当てる。
3. CLI がセル領域を予約して `surface.place` を送る。Viewport 配置なら IPC の往復だけで表示できる。
4. `surface.send` でデータをページへ送り、ページの操作は WebView2 の Web Message API を介して所有元の CLI に通知する。
5. `surface.focus` で入力先を変更する。非表示では状態を保持し、`surface.destroy` で破棄する。最後に `resource.release` で登録を解放する。

Viewport 配置の要求例。行・列はペイン左上を 0 とするセル座標、幅と高さは正のセル数。画面外にはみ出した部分はクリップする。

```json
{"v":1,"id":42,"op":"surface.place","surface":"s17","generation":1,"placement":{"mode":"viewport","row":3,"col":2,"rows":12,"cols":72}}
```

## スクロールと順序

Viewport は表示中のペインに固定する。Scrollback は通常バッファ上の出力行と列に固定し、履歴のスクロールに追従する。どちらも外側は Grid Surface として扱い、後続セルに必要な空間は CLI 側で確保する。HTML の高さに応じて後続出力を押し下げる Flow 配置は将来の検討対象。

Scrollback では IPC と PTY の到着順が入れ替わり得る。ホストが一度だけ使えるチケットを発行し、CLI が対象の出力に続けて APC（Application Program Command）マーカーを書く。VT パーサーがそのマーカーを消費した時点で、ペイン・バッファ・行・列にチケットを結び付け、IPC に配置完了を返す。IPC 要求を受け取った瞬間のカーソル座標を使うと、出力の多い場面で別の行に載ってしまう。

リサイズで再折り返しした行は論理行内の位置から再計算する。スクロール履歴から行が消えたら配置を解除する。代替画面への切り替えでは元のバッファの配置を隠す。破棄・切断でチケットを失効させ、古い世代への要求はエラーとして返す。APC を ConPTY が通さない環境では Scrollback を利用不可と通知し、Viewport 経路を維持する。

## 仕様を固定する前に検証すること

- APC の識別子と形式、ConPTY・VT パーサーでの透過性、分割受信されたマーカーの扱い。
- バージョン不一致、未知の操作、所有者不一致、古い世代、重複・期限切れチケットに対する応答。過大メッセージは長さ制限を超えた時点で読み込みを打ち切る。上限値と所有者あたりの Surface 数は負荷試験で決める。
- ページの外部遷移、ネットワーク、クリップボードの権限。静的 HTML とメッセージ往復から開始し、外部アクセスを伴う用途は個別に許可する。
- Rust / TypeScript SDK から、フォームの送信、ペインのリサイズ、クライアントの異常終了を同じライフサイクルで処理できること。
