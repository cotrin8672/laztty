# Surface プロトコル

対象は laztty のペインで動く CLI・TUI と、各 GUI で開く HTML。Orzma ソケット、登録、配置はセッションサーバーが管理する。接続先で動く CLI もそのペインのソケットを使い、手元の GUI とは既存のセッション接続で通信する。

## laztty view のフォーム往復

ペインのシェルで `laztty view [--cols N] [--rows N] FILE` を実行する。相対パスはシェルの作業フォルダーを基準とする。幅は 1〜400 列（既定 40）、高さは 1〜200 行（既定 8）。

```powershell
$answer = laztty view --cols 36 --rows 8 .\examples\webview-form.html | ConvertFrom-Json
```

ページは次のように送信する。[サンプル](../examples/webview-form.html) も参照。従来の `laztty-view` を呼ぶスクリプトではコマンドを `laztty view` に、フォームの `window.chrome.webview.postMessage(value)` をこの呼び出しに変更する。

```js
window.orzma.emit("submit", { text: field.value });
```

同じ登録から届く最初の `submit` だけが回答になる。値が `false`、`0`、`null` の場合も UTF-8 の JSON 1 行を標準出力へ返す。CLI は自分の配置と登録を解除して終了する。登録失敗や接続終了時は標準エラーに理由を書き、非ゼロで終了する。Ctrl+C で中断したときも成功値は返さない。

### 配置の順序

フォームは通常の Orzma 配置と同じ `zindex = -1` のインライン表示になる。同じ位置に前面の WebView（`zindex >= 0`）があると、その下に隠れる。フォームを操作するには、重なっている前面のページを閉じるか移動する。

CLI は対象ファイルの親フォルダーを `dir` で登録し、応答の `instance` を使って改行、APC の `Omount` と指定行数の空行を `CONOUT$` に書く。Ghostty が制御列を受け取った出力行に配置される。標準出力をリダイレクトしても配置は端末へ届く。初回投影を待つソケットの読み取り期限は 8 秒。投影後は GUI を切断しても CLI は回答を待ち続ける。再接続時はページが再生成され、未送信の入力は引き継がれない。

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

### laztty の配置拡張

`LAZTTY_ORZMA_EXT_SOCK` と `ORZMA_SOCK` が同じ文字列で、かつ `LAZTTY_ORZMA_EXT` のカンマ区切りの一覧に必要な機能があるときだけ使う。

| 機能 | 内容 |
| --- | --- |
| `offset1` | `laztty.mount` の `at`、`offset`、配置結果 |
| `zindex1` | 前後関係を指定する `zindex` |
| `viewport1` | ペインの表示域に固定する `viewport` |
| `relative1` | 親に追従する `relative_to` |
| `update1` | `laztty.update` と両命令の `interactive` |

```jsonl
{"op":"laztty.mount","instance":"11111111111111111111111111111111","rows":9,"cols":30,"at":{"row":1,"col":1},"reqId":"1"}
{"op":"laztty.mount","instance":"22222222222222222222222222222222","rows":18,"cols":64,"viewport":{"row":2,"col":1},"offset":{"x":4,"y":5},"zindex":10,"reqId":"2"}
{"op":"laztty.mount","instance":"33333333333333333333333333333333","rows":18,"cols":64,"relative_to":{"instance":"22222222222222222222222222222222","row":0,"col":0},"zindex":11,"interactive":false,"reqId":"3"}
{"op":"laztty.update","instance":"33333333333333333333333333333333","interactive":true,"reqId":"4"}
```

`laztty.mount` は `instance`、`rows`、`cols` に加え、次の位置基準をちょうど一つ指定する。サイズの範囲は通常の `mount` と同じ。

- `at` はアクティブグリッド左上からの行・列。通常画面では端末出力に追従する。
- `viewport` はペインの表示域左上からの行・列。スクロールしても動かず、縮小で表示域外に出ても拡大すると戻る。どちらの基準も `row` と `col` は 0 始まりの符号なし 16 ビット整数。
- `relative_to` は同じ接続が同じ画面に配置した親の `instance` と、親の原点からの符号付き 16 ビット整数の `row`、`col`。親が画面外でも子だけ表示できる。親の移動に追従し、親の解除や別画面への再配置で子も外れる。相対配置の深さは 1 段まで。

`offset` は物理ピクセルの `x`、`y` を組で指定する（各 0〜65535、既定 0）。表示時に各軸でセル寸法から 1 を引いた値を上限とする。子は親の切り詰め後の変位を引き継いだ上に自分の変位を加える。`zindex` は符号付き 32 ビット整数で既定は −1。負なら端末文字の背面、0 以上なら前面。同じ層では大きい値、同値なら後に配置したものが手前になる。`interactive:false` で入力を背面に通す。登録時に禁止した入力を配置で有効にすることはできない。

`laztty.update` は `zindex`、`offset`、`interactive` から 1 項目以上を指定する。省略した値、位置基準、サイズ、同順位の並びとページは維持される。再度の `laztty.mount` は省略した属性を既定値に戻す。従来の `mount` と APC も既定値を使う。

#### 配置結果と失敗

```jsonl
{"op":"laztty.mount_result","instance":"22222222222222222222222222222222","reqId":"2","ok":true}
{"op":"laztty.update_result","instance":"33333333333333333333333333333333","reqId":"4","ok":false,"error":"not_mounted"}
```

`reqId` は任意の文字列で UTF-8 で 128 バイトまで。結果の到着順は保証しない。未完了の要求にはそれぞれ違う値を付ける。親の配置成功を待ってから子を配置し、対象の配置成功を待ってから更新する。成功はサーバーでの確定を意味する。ページ読込や画面表示は別途確認する。既存のソケット `mount` と APC にはこの結果がなく、PTY とソケットは到着順が前後する。

| エラー | 条件 |
| --- | --- |
| `invalid_request` | 未知のフィールド、型・座標・基準の誤り、長すぎる要求 ID、空の更新、禁止された入力の有効化 |
| `malformed_instance`、`unknown_instance`、`not_owner` | 対象や親の ID 形式が不正、対象が未登録、または対象や親の所有接続が異なる |
| `size_out_of_range`、`placement_limit` | サイズが範囲外、または 12 件の上限に達した状態での新規配置 |
| `not_mounted`、`unknown_parent` | 更新対象が未配置、または親が未登録・未配置 |
| `nested_parent`、`parent_screen` | 自己参照や多段になる相対配置、または親が別画面にある |
| `busy`、`timeout`、`owner_gone` | 同じ接続で両命令の結果待ちが合計 32 件、受理前に 10 秒経過、またはペイン終了 |

受理後は 10 秒を過ぎても確定結果を待つ。接続が途切れたときは結果不明。ほかの命令は結果を待たずに処理される。構文が壊れた JSON は破棄する。

### 配置と登録の寿命

表示中の `instance` を再度マウントすると、ページの状態を保って位置と大きさを更新する。描画領域はペイン内にクリップされる。スクロールで見えなくなってもページの状態は保たれる。通常画面の配置は行と一緒にスクロールし、行が履歴から破棄されると解除される。代替画面に切り替えると通常画面の配置は隠れ、代替画面で作った配置は元の画面に戻ると解除される。明示的なアンマウントやアンカーの消失で解除された後、同じ `instance` をマウントすると新しいページが開く。

`mount`、`unmount`、`unregister` は送信だけでよい。ブリッジ付きの配置には `op`、`handle`、`instance`、`active` を含む `compositing` 通知が届く。いずれかの GUI で初めて投影されると `active:true`、表示された配置が解除されると `active:false` が届く。配置を解除しても登録は有効で、同じ `instance` を使って再度配置できる。`{"op":"unregister","handle":"<handle>"}` または接続の終了で登録と配置を解放する。


### 複数 GUI とページの寿命

同じペインを表示する各 GUI がそれぞれ WebView2 を生成する。すべての GUI が離脱しても登録元が生存していれば配置を維持する。再接続したページはイベントを購読してから、必要な状態を `call` で取得する。切断中の通知は再生しない。フォーカスは対象のページを操作できる前面の GUI に限る。

GUI ごとに、全ページを合わせて資産 32 件、RPC 16 件まで同時に要求できる。枠を超えた資産には 503、RPC には `overloaded` を返す。サーバーは同じ GUI への資産の本文を 1 件ずつ読み、最後のパケットを送ってから次の読み込みに進む。転送中も RPC とほかの GUI への配信は続く。GUI の受信待ちが本文の追加で 96 MiB を超える場合は、その資産だけを 503 として処理する。

回線が遅くサーバーの送信待ちが増えたときや、ダイアログ表示中などに GUI の受信待ちが増えたときは、ページ通知を一時的に省いて RPC 応答や資産の受信枠を確保する。受信済みの通知を処理した後、その GUI の表示準備ができたページに `laztty.resync`（値は `null`）を 1 回送る。差分通知を使うページはこのイベントを購読し、未保存の編集を維持して最新状態を再取得する。

ページ遷移など、順序を保つ必要がある操作は省かない。復旧確認中に受信待ちが上限に近づいた場合は、再開の判断を保留したまま確認画面を閉じ、受信済みの操作を処理する。

ページの要求番号はページ世代ごとに独立する。サーバーは中継 ID を発行し、CLI に届く `call` の `reqId` は上流ホストが発行する。CLI はその `reqId` を `reply` に入れる。要求の期限は 30 秒。ページ終了や期限切れ時は上流ホストの該当する要求も個別に終了させる。遅れた返信を別の GUI に渡さない。タイムアウトしても CLI の処理が取り消されたとは限らない。

### 注釈サンプル

66 列 × 22 行以上のペインでリポジトリのルートから実行する。[CLI](../crates/surface-ipc/examples/annotations/client.rs) と [ページ](../crates/surface-ipc/examples/annotations/page.html) にアプリ固有の通信例がある。

```powershell
cargo run --locked -p laztty-surface --example annotations
```

画像をクリックして固定ビューアを開く。`Draw` で注釈を入力可能にし、ドラッグで線を描く。`Save & done` で保存し、透過に戻る。`Close` で親と子を閉じて元画像から開き直す。Ctrl+C で終了する。

保存先はデモ CLI のメモリ。保存前の版と操作 ID を送り、同じ操作の再実行には元の結果を返す。他の GUI が先に保存した場合は競合を表示して手元の線を残す。`Reload` で破棄を確認して最新版を読み込める。保存結果が不明な場合は `Check save` で操作 ID を照会する。

起動前に環境変数 `LAZTTY_ANNOTATION_LOG` に未作成のファイル名を指定すると、配置要求・結果、クリック座標、DOM の準備と描画コールバックを JSON Lines で記録する。実際の初回表示フレーム、端末の物理セル寸法と使用した実行ファイルの版は画面計測で別に記録する。

## Orzma v2 のオフライン表示

ローカルログオン用・SSH 共有用のどちらのサーバーでも、ペインの APC を処理します。
認証済みの接続には、所有者かどうかに関係なく同じ v2 の配置と文書を配信します。
`laztty session attach --via-ssh` でも、ページは接続先サーバーではなく手元の GUI で
オフライン表示します。v2 専用の確認ダイアログはありません。
通常のペインの中から `ssh` を起動する場合は別で、端末に届く前に
[通信路で APC やマーカーの色が失われることがあります](orzma-transport.md)。
従来の登録・ソケット経路の権限や SSH ゲストの操作権限は変わりません。

オフラインページは専用の WebView2 プロファイルを使い、操作はそのページ内で完結します。
外部通信、ローカルファイル、端末へのイベント送信、ホスト連携、前面オーバーレイは使えません。
配置と文書は端末の削除コマンドまたはペインの終了で破棄され、ウィンドウの接続が切れれば
その WebView と資産応答は維持されません。
