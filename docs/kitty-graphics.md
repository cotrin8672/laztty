# Kitty Graphics Protocol の対応状況

配布用 ConPTY が受け取った KGP の APC を libghostty-vt が処理し、配置を Rune の端末グリッドと同じ DX12 描画先に合成する。通常画面と代替画面は独立した画像ストレージを持ち、上限はそれぞれ 64 MiB。転送媒体は直接転送（`t=d`）を使う。[端末の初期化](../crates/ghostty/src/native.rs) · [画像の描画](../crates/terminal-render/src/images.rs)

## 配布版での表示確認

ConPTY 同梱の laztty で PowerShell を開き、次の行を実行する。直接転送で 2 × 2 ピクセルの RGB 画像を送り、左上が赤、右上が緑、左下が青、右下が白の 4 区画を表示する。

```powershell
$esc = [char]27
[Console]::Write("${esc}_Ga=T,t=d,f=24,s=2,v=2,c=12,r=6,i=7501,q=2;/wAAAP8AAAD/////${esc}\")
```

同じペインで次を実行すると、この画像とその配置を削除する。

```powershell
[Console]::Write("${esc}_Ga=d,d=I,i=7501,q=2${esc}\")
```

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

## 実装

直接転送（`t=d`）は既定で利用できます。ローカルペインで `images.allowLocalMedia` を `true` にすると、同じ Windows マシン上の転送も有効になります。[設定例](../guide/docs/customize/config.md#kitty-graphics) · [プロトコル仕様](https://sw.kovidgoyal.net/kitty/graphics-protocol/)

| 媒体 | ローカルペインでの扱い |
| --- | --- |
| `t=f` | Ghostty がローカルの通常ファイルを読み、転送後もファイルを保持する |
| `t=t` | Ghostty が PTY ホストの一時ディレクトリとパスに含まれる `tty-graphics-protocol` を検査し、転送後に一時ファイルを削除する |
| `t=s` | Ghostty が同じ Windows セッションの名前付きマッピングを読み取り専用で開く。最後のハンドルを閉じると名前が消えるため、送信側は転送完了までハンドルを保持する。応答を求めた場合は、その応答を受け取ってから閉じる |

ファイル・一時ファイルの処理は固定版 Ghostty を使います。共有メモリは同じ版に Windows 用の差分を適用して提供します。媒体ごとの応答と所有権は `cargo test --locked -p laztty-ghostty --lib native::graphics_conformance`、圧縮・分割転送、PNG、親子配置は `cargo test --locked -p laztty-core --lib ghostty::graphics_conformance` で確認できます。[Windows 用 Ghostty 差分](../.github/actions/ghostty-vt/windows-kitty-shared-memory.patch)

名前付きセッションではホストが画像を保持します。大きい画像フレームに対応したクライアントには、表示中の画像を有界のチャンクで送ります。旧クライアントの転送上限を超える画像は、そのクライアントへのフレームから省いてテキスト表示を続けます。

libghostty-vt 1.0.2 が通常配置、Unicode プレースホルダー、親子配置を描画矩形に解決する。端末の所有スレッドが `libghostty-rs` の Safe API で矩形と画素を取得し、セルと一緒にフレームへ格納する。PNG デコーダーは最初の端末を生成する際に登録する。画像世代が同じ配置では画素を共有し、アニメーションは Ghostty が返す次のフレーム期限で更新する。[画像取得](../crates/ghostty/src/images.rs) · [固定版の PNG デコーダー](https://github.com/Uzaaft/libghostty-rs/blob/89a9fb1ff115026ec3c0c52953f9fe8ba520b96c/crates/libghostty-vt/src/sys/png.rs)

ペイン内 WebView の上に端末の画像・セルを合成する。端末内の順序は下から「背景の下の画像 → 明示セル背景 → 文字の下の画像 → 文字 → 手前の画像」。画像は所属ペインでクリップし、履歴の部分行スクロールでは文字と同じピクセル量だけ移動する。削除した配置は次の描画から消える。GPU テクスチャは画面外へのスクロールやタブ切替に備えて有界キャッシュに保持し、ペインを閉じると解放する。[ペイン座標の換算](../crates/laztty/src/host/compose/images.rs) · [描画順](../crates/terminal-render/src/lib.rs)

## Windows 実画面での結果

2026-12-07、Windows build 26300 と ConPTY 1.25.261109001 の配布版で確認した。

- 子プロセスが KGP 照会の `OK` を DA1 より先に受信した。RGB・RGBA・PNG の色と境界、画像の削除、通常画面と代替画面の独立性、分割ペインと WebView2 の重なりを画素で照合した。
- セル高 22 px で履歴を 11 px 移動し、上端の部分表示を確認した。8 列 × 10 行のままセル寸法を 9 × 22 から 10 × 24 px に変えると、2 セル幅の画像は 18 × 22 から 20 × 24 px になった。
- Unicode プレースホルダーと 2 段の親子配置が一緒にスクロールし、親の削除で消えた。アニメーションの自動更新と停止を確認した。
- Windows 版 Yazi 26.9.1 が通常の `TERM=xterm-256color` で画像を検出し、日本語名の PNG をプレビューした。下キーで次の PNG に切り替わった。MIME 判定には Yazi の `YAZI_FILE_ONE` に Git for Windows の `file.exe` を指定した。

## 履歴検索

履歴検索は、通常・代替画面の画像バイト数と分割転送の可能性を確認する。照会だけのペインや、単発転送した画像を削除したペインは従来の高速スナップショットを使える。保存中の画素がある場合は描画 API からテキストを取得する。分割転送が始まった可能性がある場合も同じ経路を使い、端末の完全リセット（RIS）まで保つ。固定版の使用量 API に未完了の転送バッファが含まれないためである。[検索経路](../crates/terminal-core/src/ghostty/search_capture.rs)

同じ日本語ログを使った Windows release ビルドで初回と 1 行追記後を別々に測定し、各試行で 9,702 件の一致を確認した。下表は OS 付属 ConPTY、KGP 入力前のペイン、変更前後を交互に 6 周測った中央値。通常ペインの初回は試行間のばらつきが大きかった。[条件と再計測手順](vt-engines.md#再計測)

| ペイン | 初回（変更前 → 変更後） | 追記後（変更前 → 変更後） |
| --- | --- | --- |
| 通常 | 24.41 → 17.56 ms | 13.35 → 14.29 ms |
| WebView 登録済み | 11.84 → 12.44 ms | 11.94 → 12.92 ms |

配布用 ConPTY では、最終実装で 3 条件を交互に 4 周測った。各セルは初回／追記後の中央値（ms）。照会への応答と単発転送画像の削除も確認した。

| ペイン | KGP 入力前 | 照会のみ | 単発転送画像を削除後 |
| --- | --- | --- | --- |
| 通常 | 11.49／11.88 | 12.39／12.38 | 11.48／11.35 |
| WebView 登録済み | 14.17／12.24 | 11.74／11.94 | 11.71／11.60 |
