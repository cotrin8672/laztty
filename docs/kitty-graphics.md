# Kitty Graphics Protocol の対応状況

単一ペイン版は Kitty Graphics Protocol をサポートしていない。Windows で最初に決めることは、対応する ConPTY の配布方法である。端末エミュレーションには Alacritty、PTY の起動には WezTerm 由来の `portable-pty 0.9.0` を使っている。

## Windows の転送試験

2026-12-03 に build 26300 の同一マシンで、同じ検証 exe の子プロセスが通常文字、Kitty の照会（`a=q`）、1 ピクセル RGB の送信と表示（`a=T`）、通常文字を順に出力した。子はコンソールの VT 出力を明示的に有効にした。親は端末パーサーへ渡す前の PTY master 側のバイト列を採取した。

| 検証 exe が使う ConPTY | 前後の文字 | 照会・転送の APC |
| --- | --- | --- |
| Windows 同梱、検証 exe の隣に DLL なし | 両方到着 | 両方消失 |
| WezTerm インストール内の `conpty.dll` と `OpenConsole.exe`（OpenConsole 1.22.2502.04002）を検証 exe の隣に配置 | 両方到着 | 両方ともバイト単位で一致 |

```powershell
cargo run --locked -p laztty-core --example kitty_transport
```

`-- --require-apc` を付けると、どちらかの APC が失われた際に終了コードが非ゼロになる。DLL 比較はテスト用の別ディレクトリで実施した。標準構成の laztty はシステムの ConPTY を使用する。現状の `portable-pty` の Windows 経路は DLL の有無で実装を選び、擬似コンソール作成フラグを内部で決定する。[portable-pty の Windows 実装](https://docs.rs/crate/portable-pty/0.9.0/source/src/win/psuedocon.rs)

## 再開時の合格条件

1. APC が通る ConPTY のバージョンと配布・検出方法を決める。Windows 標準版、同梱版でシェル・Neovim・IME・リサイズも再検証する。この判定は将来の WebView スクロールバック配置にも利用できる。
2. 分割受信、圧縮、対応する各画像形式、直接転送とローカル転送媒体、問い合わせ・応答・静粛化・失敗応答を実際のクライアントから検証する。リソースの寿命、ストレージの上限、削除も実装する。
3. セル・ピクセル寸法、切り出し、重なり順、複数配置、スクロール・再折り返し、仮想配置と Unicode プレースホルダー、親子配置を実画面で確認する。
4. アニメーションのフレーム転送・合成・再生制御と、実装時点の公式仕様の残りの項目を機能表とテストで照合する。通常の対応バイナリを起動してプロトコルの検出から最終描画まで通す。[kitty 公式 Graphics Protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/)

今回のプローブは転送可否を判定する。アプリケーションに画像対応を通知するのは、ホスト側で対応範囲を実装して検証してからにする。
