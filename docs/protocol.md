# Surface プロトコル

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

## WebView の登録と配置

ペインの子プロセスはローカル HTML を登録し、受け取った `instance` を APC または制御ソケットで配置できる。ここで扱う登録・配置には orzma と同じ形式を使う。[orzma のプロトコル](https://not-elm.github.io/orzma/protocol-reference.html) · [配置の実行例](../README.md#apc-とソケットで-html-を配置する)

### ソケットの接続と登録

接続先は環境変数 `ORZMA_SOCK` に入った Windows AF_UNIX ストリームソケットのパス。ソケットと `ORZMA_TOKEN` はペインごとに発行する。ソケットのファイルと親ディレクトリへのアクセスは laztty の実行ユーザーに限る。最初の行はトークンを含む `hello`。各メッセージは UTF-8 の JSON オブジェクト 1 行で、末尾に LF を付ける。最初の行は 4 KiB、後続の行は 32 MiB まで。正しい `hello` の後は応答を待たずに `register` を送る。ソケット操作はその接続が所有する ID に適用する。

```json
{"op":"hello","token":"<ORZMA_TOKEN>"}
{"op":"register","kind":"dir","root":"C:\\project\\examples","entry":"webview-grid.html"}
```

`root` に既存ディレクトリの絶対パスを指定し、`entry` にその配下の文書の相対パスを指定する。たとえば、HTML や SVG を登録できる。文書は要求時に開くため、登録後、初回表示の前にファイルを生成してもよい。入力を受け付けるかは `interactive` で選べる。既定値は `true`。登録が成功すると `{"ok":true,"handle":"…","instance":"…"}` が返る。失敗時は `{"ok":false,"error":"…"}` が返る。`handle` は登録を識別する値で、`instance` は配置に使う 32 桁の小文字 16 進数。

同じ内容を複数箇所に表示するには、登録した接続から `{"op":"new_instance","handle":"<handle>"}` を送り、返された `instance` を個別に配置する。同じペインの別の接続が所有する `handle` には `not_owner`、そのペインに登録がない ID には `unknown_handle` が返る。異なる内容は同じ接続から追加で `register` できる。同時にマウントできるのはペインごとに通常画面と代替画面を合わせて12件。未配置のインスタンスはこの数に含まれない。

`kind` は `dir` のほか、HTML を直接渡す `inline` と HTTP(S) ページを開く `url` を受け付ける。ローカルページは登録ごとに固有の `orzma://<handle>/` を使う。`dir` のページからは登録ルート配下の CSS、ES モジュール、画像を相対 URL で参照できる。シンボリックリンクを解決した実体が登録ルート内に収まるファイルを配信する。

```json
{"op":"register","kind":"inline","html":"<button onclick=\"window.orzma.emit('done', 1)\">完了</button>"}
{"op":"register","kind":"url","url":"https://example.com/"}
```

### ページとプログラムの通信

ローカルページは `window.orzma.call(method, params)` で登録元に応答を要求し、`emit(event, payload)` でイベントを送る。登録元からの `emit` は同じ `handle` に属するページに届き、ページ側では `window.orzma.on` と `off` で購読する。URL 登録は `bridge: true` を明示するとこの API を使えるため、通信相手として信頼するページで有効にする。

登録元は `focus` の `instance` に対象を指定し、`null` で端末へフォーカスを戻す。`set_forward_keys` で WebView にフォーカスがある間に端末へ渡すキーを設定できる。URL ページには `navigate` で移動先、戻る、進む、再読み込みを指示できる。メッセージ形式と SDK の各操作は [orzma のプロトコルリファレンス](https://not-elm.github.io/orzma/protocol-reference.html) を参照。

### APC の配置

端末出力に `ESC _` で始まり、`ST`（`ESC \`）で終わる列を書く。Ghostty の VT パーサーが APC を処理した時点のカーソル位置を、`mount` の矩形の左上にする。

```text
ESC _ Omount;n=<instance>,r=8,c=36 ST
ESC _ Ounmount;n=<instance> ST
```

APC のペイロードは ASCII で最大 1024 バイト。`r` は 1–200 行、`c` は 1–400 列。`Ounmount` に引数を付けずに送ると、現在のペインの配置を一括解除する。Windows では、子プロセスの端末出力が Ghostty に届く前に ConPTY を通る。検証機の OS 付属版はこの APC を転送せず、laztty に同梱した Microsoft 製 ConPTY 1.25.261109001 は転送した。下記のソケット経路では、同じ配置要求を子プロセスから laztty に直接送れる。

### ソケットの配置

登録を行った接続で `mount` と `unmount` を送る。`row` と `col` はアクティブな端末グリッドの左上を 0 とするセル座標。`rows` と `cols` の範囲は APC と同じ。Windows 標準の ConPTY でもこの経路を使える。

```json
{"op":"mount","instance":"<instance>","row":2,"col":2,"rows":8,"cols":36}
{"op":"unmount","instance":"<instance>"}
```

### 配置と登録の寿命

表示中の `instance` を再度マウントすると、ページの状態を保って位置と大きさを更新する。描画領域はペイン内にクリップされる。スクロールで見えなくなってもページの状態は保たれる。通常画面の配置は行と一緒にスクロールし、行が履歴から破棄されると解除される。代替画面に切り替えると通常画面の配置は隠れ、代替画面で作った配置は元の画面に戻ると解除される。明示的なアンマウントやアンカーの消失で解除された後、同じ `instance` をマウントすると新しいページが開く。

`mount`、`unmount`、`unregister` は送信だけでよい。ブリッジ付きの配置には `op`、`handle`、`instance`、`active` を含む `compositing` 通知が届く。WebView が表示されると `active:true`、表示された配置が解除されると `active:false` が届く。配置を解除しても登録は有効で、同じ `instance` を使って再度配置できる。`{"op":"unregister","handle":"<handle>"}` または接続の終了で登録と配置を解放する。
