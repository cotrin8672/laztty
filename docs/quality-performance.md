# Rust の検証時間

## ローカルで変更を確認する

履歴検索だけを変更した場合は `cargo test --locked -p laztty-core --lib search::regression` で実装に近い回帰テストを実行できる。`--lib` を指定すると端末コアの単体テスト用バイナリだけをビルドし、名前フィルターで実行するテストを絞る。ConPTY との連携を変更した場合は Windows で `cargo test --locked -p laztty-core --test conpty` を実行する。[ビルド手順](build.md)

次のコマンドは同じ Cargo 出力先を使い、初回のビルド、変更なしのビルド確認、テスト完了までの時間を計る。既定の対象は `laztty-core` の単体テスト。`--filter` はテスト名で実行範囲を絞り、`--workspace` はワークスペースのテストバイナリを選ぶ。Cargo と nextest の両方に同じテストスレッド数を渡す。Windows で Microsoft Store の `python` エイリアスが優先される環境でも、`uv` から Python を起動できる。

```powershell
$env:PROPTEST_RNG_SEED = '37'
uv run --no-project --python 3.13 python tools/bench_rust_tests.py --toolchain 1.100.1 --filter search::regression --nextest --test-threads 8
```

初回の `--no-run --timings` は Cargo 出力先の `cargo-timings/` にビルド単位の所要時間と、並列に実行された区間を保存する。テストランナーの比較には、同じビルド済みバイナリを使った試行の中央値と各試行を読む。端末に出るビルド時間やテスト実行時間と、スクリプトが計るコマンド全体の実時間を区別する。`Blocking waiting for file lock` が出た試行は他の Cargo コマンドの待ち時間も含む。 [Cargo のビルド計時](https://doc.rust-lang.org/cargo/reference/timings.html)

`--offline` は Cargo のレジストリと Git 依存の取得を制限する。Ghostty のソースと Zig パッケージも既存キャッシュから使う場合は、固定版を確認して 同じ静的ライブラリを `PKG_CONFIG_PATH` で指定する。空の `CARGO_TARGET_DIR` を使った比較では、Cargo の依存取得と Ghostty・Zig のキャッシュの状態も記録する。 [ビルド手順](build.md) · [Windows CI のビルド設定](../.github/actions/windows-build/action.yml)

nextest はテストごとにプロセスを起動する。導入を判断するときはプロセス起動の費用と、複数バイナリにまたがる並行実行の効果を同じテスト集合で確認する。ドキュメントテストは `cargo test --locked --workspace --doc` で実行する。 [nextest の実行方式](https://nexte.st/docs/design/how-it-works/) · [ドキュメントテスト](https://nexte.st/docs/running/)

## Windows での計測結果

2026 年 12 月 8 日、Windows 11 build 26300、Ryzen 7 5700X、NTFS のローカルチェックアウトで測定した。`435cca0` を起点とした作業ツリーと既存の Cargo 出力先を使い、Rust 1.100.1、Zig 0.17.1、Ghostty 1.0.2、8 テストスレッド、Proptest の seed 37 を揃えた。履歴検索は両方のランナーで 5 件成功した。

| 履歴検索 5 件 | コマンド全体の 3 試行（秒） | 中央値（秒） | テスト実行の中央値（秒） |
| --- | --- | ---: | ---: |
| Cargo と nextest 0.9.104 の計測時の `cargo test` | 2.151 / 1.953 / 1.687 | 1.953 | 1.07 |
| nextest 0.9.104 | 3.172 / 2.882 / 2.903 | 2.903 | 1.335 |
| Cargo と nextest 0.9.152 の計測時の `cargo test` | 1.868 / 1.792 / 1.798 | 1.798 | 1.21 |
| nextest 0.9.152 | 2.787 / 2.535 / 2.535 | 2.535 | 1.097 |

端末コアに変更が入った直後の `--no-run` は 4.573 秒、再実行は 0.782 秒。次の組では変更なしの `--no-run` が 0.575 秒だった。共有ビルドのロック待ちとネイティブ再ビルドが重なった別試行では 121.352 秒を観測した。

0.9.104 は Cargo 1.100 のビルド出力のパスを見つけられない警告を出した。0.9.152 では警告が解消し、同じ 5 件で Cargo のコマンド全体の時間が短かった。公開 Windows x64 アーカイブの SHA-256 は `cc6bf4b6a7ac18e462cd6c9bae67e26921b888249c2988c6acabf3df387ed9d6` と照合した。 [Cargo の出力先](https://doc.rust-lang.org/cargo/reference/build-cache.html) · [nextest の変更履歴](https://nexte.st/changelog/) · [nextest 0.9.152](https://github.com/nextest-rs/nextest/releases/tag/cargo-nextest-0.9.152)

同じ Windows の端末コア単体テスト 152 件では、共有ビルドのロック待ちが出る前の 2 組で Cargo が 1.635 / 1.935 秒、nextest 0.9.152 が 3.446 / 3.301 秒だった。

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

`main` のキャッシュミス時、配布ジョブは run 作成の 12 秒後に始まり、準備 28 秒、ビルド 626 秒、キャッシュ保存を含む後処理のステップが 32 秒だった。ヒット時の同じ区間は開始待ち 3 秒、準備 38 秒、ビルド 63 秒、後処理 1 秒。ヒット時は `debug` が最後に完了し、その準備とテストステップはそれぞれ 54 秒と 32 秒だった。 [キャッシュミスの記録](https://github.com/cotrin8672/laztty/actions/runs/47827643499) · [キャッシュヒットの記録](https://github.com/cotrin8672/laztty/actions/runs/47832495854)

Windows の計装テストに大きなばらつきがある場合は、`windows-workspace-coverage-<SHA>` の `coverage-tests.jsonl` を比較する。通常と同じ Cargo コマンドを一度実行し、端末コアのテスト件数、libtest の実時間、実行ファイルの SHA-256、プロファイル名と Rust フラグのハッシュを保存する。60 秒を超えた場合だけ、60 秒ごとに最大 12 回、テストプロセスの累積 CPU 時間（100 ns 単位）・読み書きバイト数と、ランナーの CPU 使用率・ディスク待ち行列を採る。プロセスの累積値は差分で読み、読み書きバイト数を物理ディスクの入出力とは区別する。libtest が長時間実行を通知したテストは通知後の時間も残すが、テスト全体の実行時間ではない。取消で成果物が保存されない場合でも、途中の長時間通知と取得済みのサンプルはジョブログに残る。 [Windows カバレッジ](../.github/workflows/quality.yml)

## PR と統合時の変異検査

変異検査では対象関数の全候補を毎回実行し、依存ビルドを再利用する。Ubuntu の `2e3b7d7` ではキャッシュミス時のテストビルドが 24.40 秒、同じ SHA・同じキーを復元した再実行が 4.67 秒だった。変異17件は両方ですべて検出し、変異を実行する区間はそれぞれ 19.5 秒と 17.9 秒だった。[初回](https://github.com/cotrin8672/laztty/actions/runs/48018108511/job/147312207258) · [キャッシュ復元時](https://github.com/cotrin8672/laztty/actions/runs/48018477662/job/147313373109)

Windows の `00d78cc` の初回は無変異のテストビルドに 8 分 43 秒、ホストの変異24件に 185 秒、レンダラーの変異14件に 110 秒かかった。37件はテストが検出し、`placement` の戻り値を `Some(Default::default())` にする変異1件は `Placement` が `Default` を実装していないためコンパイラが拒否した。ビルドできた変異の生き残りとタイムアウトはいずれも0件だった。[Windows の全候補の結果](https://github.com/cotrin8672/laztty/actions/runs/48016164913/job/147305682304)

Windows の専用依存キャッシュ導入後、初回の `393a23e` と、同じ依存・変異対象でキャッシュが完全一致した `b912ee7` を比較した。無変異テストのビルドは 8 分 18 秒から 1 分、Windows 変異ジョブ全体は 14 分 52 秒から 6 分 30 秒になった。両方で実行可能な37件すべてを検出した。GitHub-hosted ランナーの観測値であり、ランナーの割当やキャッシュの転送時間で変動する。[Windows 初回](https://github.com/cotrin8672/laztty/actions/runs/48018802317/job/147314609857) · [完全一致時](https://github.com/cotrin8672/laztty/actions/runs/48021306039/job/147322924730)

## GitHub-hosted Ubuntu と WSL

コミット `00d78cc`、Rust 1.100.1、Proptest の seed 37、8 テストスレッドで、両環境とも `search::regression` の 5 件が成功した。`Cargo.lock` の LF 正規化後の SHA-256 は両環境で `a7213c4b025da05286d5ae633c8fd090e20a72ecb78080e4adb0ba57d3b57d3e` だった。 [Ubuntu の比較ログ](https://github.com/cotrin8672/laztty/actions/runs/48015715809/job/147304181691)

| 実行環境 | 初回ビルド（秒） | 変更なしの `--no-run`（秒） | ウォーム実時間の 3 試行（秒） | 実時間の中央値（秒） | テスト実行の中央値（秒） |
| --- | ---: | ---: | --- | ---: | ---: |
| ローカル Windows、Cargo | 8.974 | 0.745 | 1.826 / 1.690 / 1.649 | 1.690 | 1.13 |
| ローカル Windows、nextest 0.9.152 | — | — | 2.542 / 3.083 / 2.482 | 2.542 | 1.077 |
| GitHub-hosted Ubuntu 26.04、Cargo | 19.811 | 0.127 | 1.272 / 1.278 / 1.276 | 1.276 | 1.15 |

Windows の初回は既存の Rust と Ghostty のキャッシュを使った再ビルド。Ubuntu の初回は空の出力先から実行し、依存取得と Ghostty 1.0.2 の事前ビルド済みライブラリの準備を含んだ。機材と初回のキャッシュ条件が異なる。ウォーム状態ではテスト実行がどちらも約 1.1 秒で、コマンド全体は Ubuntu 側で 0.414 秒速かった。この 5 件の確認ではローカル Windows でも Cargo の完了を約 1.7 秒で得られた。

前の Ubuntu run では `435cca0` の端末コアの単体テスト 151 件が成功し、初回の `--no-run` は 19.695 秒、変更なしでは 0.129 秒、ウォーム状態の実時間は 1.373 / 1.312 / 1.353 秒だった。Windows の端末コア単体テスト全体には Windows 固有の 1 件も含まれる。 [Ubuntu の全件ログ](https://github.com/cotrin8672/laztty/actions/runs/48014424224/job/147299941246)

ローカル環境では `wsl.exe --list --verbose` がディストリビューションなしを返した。`podman machine list` と `podman system connection list` も空で、この環境での WSL とコンテナの時間は未計測。WSL の比較ではソースと出力先を Linux 側のファイルシステムに置き、Windows と同じコミット、`Cargo.lock`、Rust・Ghostty の版、テスト範囲、並列数を使う。 [WSL のファイルシステム](https://learn.microsoft.com/en-us/windows/wsl/filesystems)

Linux で対象にできるのは端末コアとセッションの移植可能なテスト。ConPTY、WebView2、Windows 配布物の実行は Windows 側で確認する。 [Windows の検証実績](validation.md)

Windows のカバレッジで、子プロセスを強制終了しない core・display・geometry・render・session・wire の単体テストは、実行終了時にクレート別のプロファイルへ書き出す。ホスト、統合テスト、E2E は連続記録を維持する。検査対象を増やす場合は `tools/quality_coverage_runner.py` とそのテストを確認し、強制終了する子を追加した場合は連続記録に戻す。速度はキャッシュの一致とランナー負荷を揃えて各バイナリの `test result` とジョブ全体の時間を比較する。
