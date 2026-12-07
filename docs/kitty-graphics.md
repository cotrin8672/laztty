# Kitty Graphics Protocol の対応状況

現在の laztty は Ghostty の Kitty 画像ストレージ上限を 0 に設定している。画像描画は今後の対象で、Windows での APC 転送は下記の単独試験で確認できる。[端末の初期化](../crates/terminal-core/src/ghostty/native.rs) · [アーキテクチャ](architecture.md)

## Windows の転送試験

検証用の子プロセスが VT 出力を有効にし、通常文字、Kitty の照会（`a=q`）、1 ピクセル RGB の送信と表示（`a=T`）、通常文字を順に書く。親は端末パーサーに渡す前の PTY master 側でバイト列を照合する。[転送試験のコード](../crates/terminal-core/examples/kitty_transport.rs)

2026-12-07 に Windows build 26300 で、同じ検証 exe を OS 付属の ConPTY と、laztty の配布用 Microsoft ConPTY 1.25.261109001 で実行した。前後の通常文字は両方で届いた。Kitty の照会と送信の APC は OS 付属版では届かず、配布用 ConPTY ではどちらもバイト単位で一致した。

Windows x64 の配布ビルド後に次を実行する。`--require-apc` は、照会または送信の APC が失われると非ゼロで終了する。[配布ビルドの手順](build.md)

```powershell
cargo build --locked -p laztty-core --example kitty_transport
.\target\debug\examples\kitty_transport.exe

$bin = '.\target\windows-x64\daily'
$probe = '.\target\kitty-transport'
New-Item -ItemType Directory -Force -Path $probe | Out-Null
$files = @(
    '.\target\debug\examples\kitty_transport.exe'
    (Join-Path $bin 'conpty.dll')
    (Join-Path $bin 'OpenConsole.exe')
)
Copy-Item -LiteralPath $files -Destination $probe
& (Join-Path $probe 'kitty_transport.exe') --require-apc
```

### 単一ペイン版の比較記録

2026-12-03 に同じ Windows build 26300 で採取した。試験時の端末エミュレーションは Alacritty、PTY の起動は `portable-pty 0.9.0` を使用した。

| 検証 exe が使う ConPTY | 前後の文字 | 照会・転送の APC |
| --- | --- | --- |
| Windows 同梱、検証 exe の隣に DLL なし | 両方到着 | 両方消失 |
| WezTerm インストール内の `conpty.dll` と `OpenConsole.exe`（OpenConsole 1.22.2502.04002）を検証 exe の隣に配置 | 両方到着 | 両方ともバイト単位で一致 |

DLL の比較はテスト用の別ディレクトリで実施した。試験当時の標準構成はシステムの ConPTY を使用した。[portable-pty の Windows 実装](https://docs.rs/crate/portable-pty/0.9.0/source/src/win/psuedocon.rs)

## 再開時の合格条件

1. 配布用 ConPTY で転送試験を通し、対応するクライアントからの検出、問い合わせと応答、画像描画を実ウィンドウで照合する。
2. 分割受信、圧縮、画像形式、直接転送とローカル転送媒体、静粛化と失敗応答、画像の寿命、容量上限、削除を検証する。
3. セル・ピクセル寸法、切り出し、重なり順、複数配置、履歴スクロールと再折り返し、仮想配置、Unicode プレースホルダー、親子配置を確認する。
4. アニメーションのフレーム転送・合成・再生制御をクライアントから確認する。[kitty 公式 Graphics Protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/)

今回のプローブは転送可否を判定する。アプリケーションに画像対応を通知するのは、ホスト側で対応範囲を実装して検証してからにする。
