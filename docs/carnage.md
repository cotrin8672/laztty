# Windows で Carnage Driver を試す

`laztty` の関数本体を編集したときの型検査に使う。通常のビルド、テスト、CI、配布には従来の Cargo を使う。作業ディレクトリはこの worktree のルート。

## 起動と確認

未導入なら先に下の初回セットアップを行う。PowerShell 7.4 以降で次のコマンドを実行する。常駐プロセスは初回にワークスペース全体をチェックする。ログに `listening` が出るまで待つ。

```powershell
$env:CARNAGE_CACHE_DIR = (Join-Path $PWD.Path 'target/carnage-cache')
rustup run nightly-2026-12-28 ./target/carnage/carnage.exe daemon -w .
```

別の PowerShell も同じ worktree で開く。起動確認後に関数本体を編集してチェックする。

```powershell
$env:CARNAGE_CACHE_DIR = (Join-Path $PWD.Path 'target/carnage-cache')
rustup run nightly-2026-12-28 ./target/carnage/carnage.exe status -w .
rustup run nightly-2026-12-28 ./target/carnage/carnage.exe check -w . -p laztty -v
```

`driver=ready` は起動状態を示す。実際に変更関数を検査したときは `daemon-driver-targeted`、型エラーなら `daemon-driver-error` が出る。通常の Cargo に戻る場合は、次の編集で `-v` を `--json` に替えて `fallback_reason` を読む。終了時は `rustup run nightly-2026-12-28 ./target/carnage/carnage.exe stop -w .` を実行する。

## 初回セットアップ

[Windows 対応 PR #17](https://github.com/stefanpenner/carnage/pull/17) の固定コミットを一時ディレクトリに用意する。通常の Rust やインストール済みの Carnage は置き換えない。

```powershell
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$src = Join-Path $env:TEMP ("carnage-" + [guid]::NewGuid())
git init $src
git -C $src fetch --depth 1 https://github.com/stefanpenner/carnage.git 6a11ea067d7ad33d7b7db29f81e85e509ed1779b
git -C $src checkout --detach FETCH_HEAD
git -C $src apply (Resolve-Path tools/carnage-windows.patch)
rustup toolchain install 1.101.0 --profile minimal
rustup toolchain install nightly-2026-12-28 --profile minimal --component rustc-dev
rustup run 1.101.0 cargo build --manifest-path "$src/Cargo.toml" --locked --release -p carnage --bin carnage
rustup run nightly-2026-12-28 cargo build --manifest-path "$src/crates/carnage-driver/Cargo.toml" --locked --release
New-Item -ItemType Directory -Force target/carnage | Out-Null
Copy-Item "$src/target/release/carnage.exe","$src/crates/carnage-driver/target/release/carnage-driver.exe" target/carnage
```

## 更新時の確認項目

- Windows で Cargo が長い引数を `@ファイル` で渡しても、Carnage が一時ファイルの削除前に中身を記録し、常駐なしでも再実行できる。
- `laztty` のライブラリと同名の実行ファイルで記録が上書きされず、`config/script/load.rs` 内の `ends_with_ci` の変更に対して Driver が作動する。戻り値を一時的に `123u32` にすると `E0308` で失敗し、戻すと成功する。
- 共有テストデータの `include!` は両方のクレートでリテラルの相対パスを維持する。動的なパスが一つでも依存範囲内にあると、テスト専用のファイルでも通常の検査に戻る。
