# Rust の検証時間

## ローカルで変更を確認する

履歴検索だけを変更した場合は `cargo test --locked -p laztty-core --lib search::regression` で実装に近い回帰テストを実行できる。`--lib` を指定すると端末コアの単体テスト用バイナリだけをビルドし、名前フィルターで実行するテストを絞る。ConPTY との連携を変更した場合は Windows で `cargo test --locked -p laztty-core --test conpty` を実行する。[ビルド手順](build.md)

次のコマンドは同じ Cargo 出力先を使い、初回のビルド、変更なしのビルド確認、テスト完了までの時間を計る。既定の対象は `laztty-core` の単体テストで、`--workspace` を付けるとワークスペースのテストバイナリを選ぶ。Cargo と nextest を比較するときは同じテストスレッド数を指定する。

```powershell
python tools/bench_rust_tests.py --toolchain 1.100.1 --nextest --test-threads 8
```

初回の `--no-run --timings` は Cargo 出力先の `cargo-timings/` にビルド単位の所要時間と、並列に実行された区間を保存する。テストランナーの比較には、同じビルド済みバイナリを使った試行の中央値と各試行を読む。端末に出るビルド時間やテスト実行時間と、スクリプトが計るコマンド全体の実時間を区別する。`Blocking waiting for file lock` が出た試行は他の Cargo コマンドの待ち時間も含む。 [Cargo のビルド計時](https://doc.rust-lang.org/cargo/reference/timings.html)

`--offline` は Cargo のレジストリと Git 依存の取得を制限する。Ghostty のソースと Zig パッケージも既存キャッシュから使う場合は、固定版を確認して `GHOSTTY_VT_RS_SYS_CACHE_DIR` と `GHOSTTY_ZIG_SYSTEM_DIR` を指定する。空の `CARGO_TARGET_DIR` を使った比較では、Cargo の依存取得と Ghostty・Zig のキャッシュの状態も記録する。 [ビルド手順](build.md) · [固定版のビルドスクリプト](https://docs.rs/crate/ghostty-vt-rs-sys/0.3.1/source/build.rs)

nextest はテストごとにプロセスを起動する。導入を判断するときはプロセス起動の費用と、複数バイナリにまたがる並行実行の効果を同じテスト集合で確認する。ドキュメントテストは `cargo test --locked --workspace --doc` で実行する。 [nextest の実行方式](https://nexte.st/docs/design/how-it-works/) · [ドキュメントテスト](https://nexte.st/docs/running/)

## Windows CI の待ち時間

GitHub Actions の run 作成から必須 `check` の完了までを計測した。ジョブの列はそれぞれの開始から完了までの秒数。ビルドとテストの列は該当するステップ全体の秒数。直列実行時は `check` 自体がすべての Windows 検査を実行していた。

| Run | イベント | Rust / ネイティブ入力キャッシュ | `debug` | `distribution` | Clippy | `cargo test` | 配布ビルド | `check` まで |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [47820042292](https://github.com/cotrin8672/laztty/actions/runs/47820042292) | PR | レジストリのみ、直列 | — | — | 454 | 187 | 829 | 1,654 |
| [47825374562](https://github.com/cotrin8672/laztty/actions/runs/47825374562) | PR | ミス / ミス | 722 | 638 | 429 | 181 | 589 | 730 |
| [47827643499](https://github.com/cotrin8672/laztty/actions/runs/47827643499) | `main` push | ミス / ミス | 638 | 720 | 339 | 145 | 626 | 739 |
| [47832495854](https://github.com/cotrin8672/laztty/actions/runs/47832495854) | `main` push | 完全一致 / ヒット | 145 | 128 | 19 | 32 | 63 | 156 |
| [47831699916](https://github.com/cotrin8672/laztty/actions/runs/47831699916) | PR | 完全一致 / ヒット | 157 | 196 | 20 | 40 | 88 | 218 |
| [47970910996](https://github.com/cotrin8672/laztty/actions/runs/47970910996) | PR | 部分一致 / ヒット | 223 | 237 | 27 | 69 | 139 | 263 |

上の記録は異なるコミットとランナーで観測した値。並列実行の `check` は遅い側のジョブを待つ。直近 2 件の PR は配布ジョブが最後に完了し、待ち時間は配布側で決まった。部分一致の PR は `cargo test` ステップ 69 秒のうち、Cargo がテストバイナリのビルド完了を出すまでに 57.10 秒かかった。CI の時間改善を検証する場合は、同じ SHA・イベント・キャッシュ状態で比較し、ビルド完了時刻と必須チェックの完了時刻を確認する。 [PR のテストログ](https://github.com/cotrin8672/laztty/actions/runs/47970910996/job/147156591233) · [Windows CI の定義](../.github/workflows/windows.yml)

## Linux と WSL の計測条件

ローカル環境では `wsl.exe --list --verbose` がディストリビューションなしを返した。`podman machine list` と `podman system connection list` も空で、この環境での WSL とコンテナの時間は未計測。比較する場合は Windows と同じコミット、`Cargo.lock`、Rust・Zig・Ghostty の版、テスト範囲、並列数を使う。WSL ではソースと出力先を Linux 側のファイルシステムに置く。GitHub-hosted Linux の時間を載せる場合は、ランナーとキャッシュ状態も記録する。 [WSL のファイルシステム](https://learn.microsoft.com/en-us/windows/wsl/filesystems)

Linux で対象にできるのは端末コアとセッションの移植可能なテスト。ConPTY、WebView2、Windows 配布物の実行は Windows 側で確認する。 [Windows の検証実績](validation.md)
