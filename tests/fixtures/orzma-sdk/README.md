# orzma SDK の Windows 互換性試験

Rust の `ratatui_orzma` とページ側の `@orzma/web` は、ともに上流の 0.6.1 に固定する。Rust のクライアントは SDK の `OrzmaBackend` と `WebviewWidget` で配置する。JavaScript のページは npm パッケージを直接読み込む。[上流リリース](https://github.com/not-elm/orzma/releases/tag/v0.6.1)

リポジトリのルートから試験クライアントをビルドして、検証する配布フォルダーを指定する。

```powershell
npm ci --ignore-scripts --prefix tests/fixtures/orzma-sdk
cargo build --locked --manifest-path tests/fixtures/orzma-sdk/Cargo.toml --target-dir target/orzma-sdk-fixture
uv run --script tools/check_orzma_sdk_windows.py target/windows-x64/daily --case full
uv run --script tools/check_orzma_sdk_windows.py target/windows-x64/daily --case compatibility
```

| `--case` | 検証内容 |
| --- | --- |
| `smoke` | SDK の接続、ローカル HTML の登録、配置、移動、解除 |
| `multi` | 同じ登録の複数インスタンス、別の登録、接続ごとの所有権、兄弟インスタンスの寿命 |
| `content` | 登録種別、ローカルアセット、preload、ループバック URL のナビゲーションと URL ブリッジ |
| `controls` | 登録種別、ローカルアセット、preload、ループバック URL のナビゲーション、同一ペイン内の連続フォーカスと分割後のキー転送、ショートカット |
| `iframe` | 同一オリジンと別オリジンの二重 iframe で通常入力、PTY への一度だけの転送、リーダーによる解除、子の再読み込み後の入力を確認 |
| `full` | 上記に加えて両 SDK の JSON と `Uint8Array` の往復、RPC 拒否、イベント、再配置後の新しい DOM |
| `compatibility` | 下記5ケースをまとめて実行 |
| `same-document` | フラグメントへの移動、履歴の戻る・進む、各移動後の `urlChanged` と同じ DOM への `emit` 配信 |
| `directory-assets` | HTML 作成前のディレクトリ登録、preload 間のレキシカル変数共有、ページのスクリプトより前の実行、SVG を含むページと SVG 自体の描画、GET・HEAD の本文と `Content-Length` |
| `document-ready` | 画像の HTTP 応答を待っているページの描画、`emit` の受信、ネイティブのクリックと入力、フォーカス通知、垂直・水平ホイール、フォーカス解除後の端末へのホイール入力 |
| `clipboard-keys` | 直接の Ctrl+C/V はページで受信し、同じキーのリーダー・キーテーブル割り当ては端末で実行。ページで既定の編集動作を取り消す |
| `hidden-tab` | 非表示タブの初回 `compositing` とページ起動時のイベント、フォーカス要求の無視、同じ DOM へのタブ表示後のネイティブ入力 |

試験は非表示の専用 Windows デスクトップで実ウィンドウを起動する。実行したバイナリのハッシュ、ソケット接続、DOM、スクリーンショットの結果は `target/measurements/orzma-sdk/` に残る。

子 iframe の試験は、クリックした入力欄で発生したブラウザーのイベントと PTY が受け取ったキーを照合する。印字キーは押下に対する文字処理を観測してから解放を送る。別オリジンの子は別ポートのループバックサーバーから読み込む。HTTP 204 で元の文書が残った場合もキー転送を確認し、トップページと二つの iframe のブリッジ状態を記録する。

## ドライバーから SDK を操作する

実行ファイルへケースフォルダーを渡す。省略時はペインの作業ディレクトリを使う。クライアントは接続後に `ready.json` を作り、`command.json` のオブジェクトを一つずつ処理して `reply.json` を返す。ローカル HTML のルートはケース配下の `ui`。

| `action` | フィールド |
| --- | --- |
| `register` | `name` と `entry`、`html`、`url` のいずれか。必要に応じて `interactive`、`bridge`、`preload`、`forward_keys` を付ける |
| `new_instance` | 登録に付けた `handle` 名、新しい `name` |
| `mount` | `instance` 名と `row`、`col`、`rows`、`cols` |
| `unmount`、`focus` | `instance` 名 |
| `focus_pair` | `first`、`second` の順に応答を待たずフォーカス要求を送る |
| `navigate` | `instance` 名と `navigation`。値は `"back"`、`"forward"`、`"reload"`、`{"to":"…"}` |
| `forward_keys` | 登録の `handle` 名と変更後の `keys` の配列 |
| `emit` | 登録の `handle` 名と `event`、`payload` |
| `read_events`、`read_focus`、`read_urls` | 登録の `handle` 名 |
| `status`、`read_keys`、`blur`、`quit` | 追加フィールドなし |

登録の最初のインスタンスは登録と同じ `name` で操作する。応答の `data` に上流 SDK が受け取った実際の ID が入る。所有権確認用の `try_foreign_mount` は、渡された実 ID の `id` を同じペインの別の SDK 接続で配置し、同じ接続からの登録応答まで待つ。SDK を使った登録の解放は `quit` による接続終了で確認する。
