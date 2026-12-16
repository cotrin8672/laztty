# セッションの WebView と資産

同じセッションを二つのウィンドウで開くと、両方に同じ配置が届く。片方のフォームに入力した文字はそのウィンドウだけに見える。どちらかが送信すると、待機中の `laztty view` が最初の回答を標準出力に一度だけ書き、両方のフォームが閉じる。

```mermaid
flowchart LR
    App["ペイン内のアプリ / laztty view"] -->|APC| PTY
    App <-->|Orzma ソケット| Server["セッションサーバー"]
    PTY -->|行・配置| Server
    Server <-->|配置・資産・RPC| A["GUI A の WebView2"]
    Server <-->|SSH ブリッジ| B["GUI B の WebView2"]
```

## 状態の寿命

| 所有者 | 保持するもの | いつ失うか |
| --- | --- | --- |
| ペイン内のアプリ | 文書、保存した注釈など、再表示に必要なデータ | アプリの保存方法による |
| サーバー | ソケットの登録、配置、ページの配送先と未完了の呼び出し | 登録解除、ペイン終了、サーバー終了。接続に属する呼び出しは切断時にも取り消す |
| 各 GUI | Controller、DOM、未送信の入力、IME、ポインターの状態 | ページ破棄または切断。再接続ではページを新しく開く |

全 GUI を閉じても、実行中のアプリと配置は残る。OS の再起動をまたぐ復旧では、OSC 7577 に対応したアプリが文書を開き直し、再登録する。HTML、DOM、ソケットの識別子をワークスペースに保存しない。

## 表示と入力

サーバーは [Orzma の登録と配置](../protocol.md)をペインに結び付け、端末のスナップショットに各配置を含める。各 GUI は自分の DPI と履歴位置を使って、セルから物理ピクセルへ変換する。合成順はペイン背景、inline、端末セル、overlay。ページの移動や層の変更では同じ Controller を使う。クリック先は表示済みの範囲から手前順に選ぶ。登録と配置の両方が入力を許すページだけを対象にする。

[画面、通知、資産の通信](../../crates/laztty/src/session_wire/window.rs)では、画面の Poll 応答と独立にイベントや RPC の応答を受け取る。画像を含む大きな画面と資産を分割し、同じ接続で転送する。GUI はページの世代を付けて通信し、閉じたページへの遅い応答は次のページに渡さない。HTML の描画とポインター処理は GUI 内で完結する。

## SSH で開く

1. 接続先で `laztty session new work --ssh-share` を実行し、そのペインでアプリを起動する。
2. 手元の PC で `laztty session attach work --via-ssh desktop-home` を実行する。接続先名は自分の SSH 設定に合わせる。
3. 接続先の HTML と JavaScript を手元で開くか選ぶ。拒否しても端末は操作できる。再接続時にはもう一度選ぶ。

共有は自分の別の PC など、セッションの操作を任せられる相手に限る。`--ssh-share` を付けたセッションでは、すべての Orzma 登録が共有対象になる。参加者はフォームに回答でき、ページを通じてアプリが公開する RPC も呼び出せる。手元の実行確認で選ぶのは、その接続で HTML と JavaScript を開くかどうかだけで、アプリ別の権限は設定できない。非公開の作業は別セッションで行う。

通常の SSH シェルには転送しない。接続の両端に通信版 2 が必要。

SSH ではインライン HTML と登録ディレクトリの資産をサーバーから取得する。外部 URL の登録は対象外。許可した接続ごとに WebView2 の一時データ領域を作る。接続終了時は Controller を閉じ、ブラウザープロセスの終了を確認してからデータを回収する。ファイルが使用中の場合は削除を保留する。

## Windows での確認

```powershell
uv run --script tools/check_shared_webview_windows.py
uv run --script tools/check_shared_webview_windows.py --socket
uv run --script tools/check_shared_webview_windows.py --placement
uv run --script tools/check_shared_webview_windows.py --blur
uv run --script tools/check_shared_webview_windows.py --split-blur
```

順に、フォームの独立した入力と再接続、登録ディレクトリからの再読込、親子配置の前後関係・入力透過・DOM の継続・連鎖解除を調べる。配布物を検証する場合は `--binary` で展開した `laztty.exe` を指定する。
