# Rust テストの実行確認

## 既定のワークスペーステスト

Windows で `python tools/check_test_execution.py` を実行すると、`cargo +stable test --locked --workspace` に `-- --list` と `-- --list --ignored` を付けて全件と無視指定をそれぞれ列挙する。同じ設定の通常テストを一度実行し、実行ファイルまたは doctest のクレートごとに名前、成否、無視指定、集計を照合する。

未実行、重複、対象外の混入、無視指定の不一致、フィルターによる部分実行、集計の欠落、通常テストが全体で 0 件の場合は失敗する。個別のターゲットは列挙と一致すれば 0 件でもよい。ログとともに `target/quality/test-execution.json` に対象別の結果と合計、失敗時はエラーを出力する。

照合範囲はそのビルドで列挙できたテスト。既定の feature でコンパイルされないテストや削除されたテストは、この照合だけでは検出できない。

## 通常実行から外れるテスト

`python tools/test_inventory.py` はルートの Cargo ワークスペース各メンバーから `#[ignore]` を探し、ソース位置、テスト名、必要な feature、実行先、除外理由を表示する。Python 3.11 以上で実行できる。OS や feature でコンパイル対象から外れるソースも読む。ワークスペース外の vendor と fuzz、マクロ展開で生成されるテストは対象外。

一覧は実行予定を示す。個別の合格は [Windows CI](../.github/workflows/windows.yml) の `debug` ログで確認する。特に `--no-run` はコンパイルだけを行う。

| 実行先 | 実行条件と確認内容 |
| --- | --- |
| debug | [Windows 用スクリプト](../tools/check_windows_native.py) が DX12 のカード・画像と、Win32 のクリップボード・OLE ドロップ、同梱 ConPTY での OSC 7577 受信を検査する。 |
| conditional (ABI) | Ghostty、端末コア、依存関係、関連するビルド・CI 変更時などに Clang でヘッダーとバインディングを照合する。 |
| conditional (--external) | 端末コア、Cargo の依存関係、関連するビルド・CI 変更時などに、固定版の Neovim、Nushell、bat で ConPTY を検証する。比較元のない手動・定期実行も両方の条件付き検査を含む。 |
| child of … | 指定の親テストが専用の引数や環境で起動する子プロセス。単独で実行しない。 |
| manual (desktop fixture) | `tools/check_dormant_window_windows.py` が対話デスクトップで起動する待機ペインの試験用サーバー。単独では実行しない。 |
| manual | Bun の実行環境を使う設定検査と、CI で実行しない描画検査。必要な Windows デスクトップ、DX12 デバイス、フォントを用意して個別に実行する。 |

[Windows のビルド環境](build.md)を準備し、次のコマンドで通常の追加検査と外部アプリ検査を再現できる。

```powershell
python tools/check_windows_native.py --external
cargo test --locked -p laztty-ghostty --test ghostty_abi -- --include-ignored
```

ドロップ検査では OLE が返すファイル URI と作成したパスを照合する。Windows の一時ディレクトリに `RUNNER~1` のような短縮名がある場合、シェルが返す長い名前と一致しない。検査スクリプトは子プロセスの `TEMP` と `TMP` に専用ディレクトリの長いパスを渡す。

Bun の設定検査は PATH に Bun を入れ、空の一時フォルダーに実パッケージを用意して実行する。Bun 1.4.2 で確認した。

```powershell
$env:LAZTTY_BUN_FIXTURE = (New-Item -ItemType Directory -Path (Join-Path $env:TEMP ([guid]::NewGuid()))).FullName
bun add --cwd $env:LAZTTY_BUN_FIXTURE --ignore-scripts @iconify-icons/lucide@2.0.46 clsx@2.1.1
cargo test --locked -p laztty --lib load::bun -- --ignored
```

手動の描画検査は `--list` で実際にビルドされた名前を確認し、一覧の名前を `--exact` に渡す。実行結果に対象名と `ok` があることを確認する。

```powershell
cargo test --locked -p laztty-render -p laztty --lib --features laztty-render/gpu-audit -- --ignored --list
cargo test --locked -p laztty-render -p laztty --lib --features laztty-render/gpu-audit -- --ignored --exact trial::focused_and_inactive_cursor_pixels --nocapture
```

`audit` は Cascadia Mono と UDEV Gothic 35NFLG、`rune_font` は UDEV Gothic 35NFLG と MS Gothic を使う。`trial::render_trial` の計測値は同じ機材・ビルド構成で比較する。

追加時は `#[ignore = "理由"]` を関数の直前に置き、Windows 用スクリプトの実行リストか、[棚卸しスクリプト](../tools/test_inventory.py) の手動対象・子プロセスに登録する。未分類、二重登録、削除後も残る登録は検査に失敗する。モジュール構造や feature を変更したら、ソース位置から求めた名前・feature も実際の `--list` と照合する。
