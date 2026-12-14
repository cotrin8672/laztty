# WebView ホスト・フォーム・資産

## プロセスと資源の寿命

| 主体 | 所有するもの | 実装の入口 |
| --- | --- | --- |
| セッションサーバー | ペインの Surface リスナー、接続の所有者、資産ディレクトリへの権限、登録、アンカー、フォーム要求 ID と応答先 | [フォームの受付](../../crates/laztty/src/session_server/surface/forms.rs)、[既存の Surface IPC](../../crates/surface-ipc/src/server.rs) をペイン生成・終了に接続 |
| WebView ホスト | ログオンセッション内の専用プロセス、メッセージループと STA、HWND、Controller、DOM、JS ヒープ、実際のフォーム編集状態 | [WebView 実装](../../crates/laztty/src/webview.rs) からウィンドウ所有者への参照を分離。サーバーが起動・監視し、GUI がゼロでもページを維持 |
| 接続中の GUI | 表示面の合成、表示する位置・クリップ、入力座標、ローカル IME の候補位置 | [画面の合成](../../crates/laztty/src/session_window/surfaces.rs) と [入力の転送](../../crates/laztty/src/session_window/surfaces/input.rs) に同じペイン配置とスクロール量を使う |

ページを開くとき、サーバーが所有者と登録を照合し、ホストがページを一度生成する。各 GUI に同じ面の更新を配る。GUI を閉じてもページと呼び出し元への応答先は維持する。接続ゼロの間に届く要求も受け付け、再接続時に未完了のフォームを提示する。

## フォームの状態遷移

Pending → Submitted または Cancelled / Failed をサーバーの一回の状態更新として確定する。送信、利用者の明示取消、呼出元切断、ペイン終了、ホスト障害の各イベントに要求 ID を付ける。GUI 切断は Pending のまま。二つの GUI が送信した場合は先に確定した結果を返し、後着の操作は完了済みとして表示から取り除く。呼出元切断なら応答先を解放する。ホストはサーバーとの監視パイプで EOF を検出したらページと Controller を破棄して終了する。サーバー消失時は既存の Surface 接続にも EOF が届き、要求を新世代へ再生しない。ページのクラッシュで編集内容を消失した場合は明示的な失敗として通知する。

## 描画面と入力の実現性を確定する試験

WebView2 の composition controller はホストの visual tree に接続し、マウス・ポインターを転送できる。別プロセスへの連続画面配信と日本語 IME は実機試験が必要になる。[Microsoft の Composition Controller 仕様](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2compositioncontroller)

PR 6 の先頭で、GUI から独立したホスト上に textarea と JS カウンターを置き、ローカル GUI 2 個に表示する。SSH 経由の同じ試験はブリッジが入る PR 7 で行う。ローカルの共有描画面と、ホスト側で取得した画像の転送を比較し、クリック・スクロール・文字入力・IME 確定・フォーカス移動・透明部分の合成を試す。いずれかが成立しなければ転送方式を見直し、同じページを維持する条件で再試験する。合格は GUI 強制終了前後でページ識別子、カウンター、未送信入力、呼出元 PID が連続し、送信結果が一度だけ届くこと。既存の APC とソケット API はペイン内のアプリから同じ入力で使用できることも検査する。

## ローカル実装と検証手順

サーバーはフォームまたはソケットから最初のページを受け付けたときに、ペイン専用の [WebView ホスト](../../crates/laztty/src/surface_host/process.rs) を起動する。登録済みのディレクトリは子プロセスへハンドルを複製して渡す。ホストは非表示の HWND と WebView2 を所有し、[画面取得](../../crates/laztty/src/surface_host/child/capture.rs) で得た PNG とキャレット位置の変化をサーバーへ通知する。各 GUI は最後に表示できた画面を基準に、クリップ前のビューポート座標へポインター位置を戻す。マウス入力は WebView2 の `SendMouseInput`、キー・変換中文字列・確定文字列は DevTools の `Input` メソッドに渡す。

バイナリ通信を使うローカルの Owner 窓では、直前のスナップショットの受信確認が取れ、ペイン ID・文書 ID・PNG が一致した場合に限り、[PNG の再送を省く](../../crates/laztty/src/session_wire/surface_cache.rs)。位置やフォーカスなどは毎回送る。再利用のために保持する PNG は接続ごとに合計 16 MiB までで、再接続時には画像を含めて送り直す。ゲスト窓にも画像は表示するが、WebView をマウスやキーの入力先にしない。

Windows で [ネイティブ依存の準備](../build.md) を済ませ、リポジトリ直下で実行する。[検証スクリプト](../../tools/check_shared_webview_windows.py) は専用デスクトップ、別の実行ファイルハッシュ、作業用の設定とブラウザープロファイルを使う。

```powershell
cargo build --locked -j 2 -p laztty -p laztty-surface --bins
uv run --script tools/check_shared_webview_windows.py --out target/shared-form
uv run --script tools/check_shared_webview_windows.py --socket --out target/shared-socket
$probe = cargo test --locked -j 2 -p laztty --bin laztty --no-run --message-format=json |
    ConvertFrom-Json | Where-Object { $_.profile.test -and $_.target.name -eq 'laztty' } |
    Select-Object -ExpandProperty executable
uv run --script tools/check_shared_webview_windows.py --probe $probe --out target/shared-host
```

- 通常実行では、1 窓目でカウンターを増やし、2 窓目でホイールと文字を入力する。両方の GUI を強制終了して呼び出し元とホストの生存を確かめ、再接続後にページ ID、カウンター、入力値、ホイール回数を 1 件の JSON 応答で照合する。
- `--socket` は既存の Orzma ソケットでディレクトリを登録し、APC で配置する。透明領域から下の端末の指定色が見え、クリックによる色変更が再接続後も残ることを確認する。両試験の画面と判定結果は指定した出力先の PNG と `result.json` に残る。
- `--probe` では非表示でもページの準備が終わり、表示要求まで画像を送らないことを確認する。専用ホストに直接「にほん」の変換中イベントと「日本」の確定イベントを送り、リサイズ後にキャレット座標と送信値を確認する。計測がページ本文に要素を追加・削除していないことも `MutationObserver` で検査する。続けて同じホストでフォームを 1 件ずつ閉じて開き直し、最後にディレクトリ資産の PNG に指定した不透明色と透明画素が含まれることを確認する。

`--probe` の出力先にある `probe.log` にランタイム、`createValueRange` の有無、キャレットの物理座標を記録する。単語の折り返しとタブを含む `textarea` では、対応環境で横位置を誤差 2 px 以内、未対応環境で入力欄の幅に収まることを確認し、どちらでも行の位置を照合する。単一行の `input` では通常の計測と API が例外を返すケースで同じ精度を求める。

## 現時点の制約

少なくとも 1 窓の表示範囲にあるページだけ、最短 66 ms 間隔で画面を取得する。どの窓にも表示されていない間もページと通信は維持し、新しい画像取得を止める。同時に処理するのは 1 ページにつき 1 件。1 ページの上限は幅・高さが各 16,384 px、合計 16,777,216 画素。スナップショットの画像容量の上限を超えたページはサーバーから送らないが、表示範囲にある間はホストでの画面取得が続く。

最後の文書を閉じてもホストは待機し、次のフォームやマウントに再利用する。ホストが終了した場合は次の要求で起動する。1 ペインでのプロセス起動試行は初回と起動失敗を含めて 30 秒間に 3 回まで。起動済みのホストで文書を開く回数にこの制限はかからない。

キャレット位置はフォーカスのある文書でだけ計測する。テキスト入力欄ではページの DOM に要素を挿入せず、[`createValueRange()`](https://microsoftedge.github.io/Demos/opaque-range/) で WebView2 がレイアウトした位置を読む。未対応のランタイムや、例外や空の矩形が返る場合は `OffscreenCanvas` で文字幅を測るため、単語の折り返しやタブ、複雑な文字組みで候補位置にずれが生じうる。共有 GPU 描画面との性能比較、SSH 経由の同一試験、日本語 IME 本体を使った候補ウィンドウの位置と確定操作はこの手順の検証範囲に含まれない。
