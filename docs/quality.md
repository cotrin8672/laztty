# Rust の変更を検証する

変更箇所ごとに、ユーザー操作、壊れると観測される結果、正しい値の根拠を決める。検査の選び方は[品質検証スキル](../.agents/skills/select-rust-quality-checks/SKILL.md)、実行時間と環境の選び方は[ローカルと CI の計測](quality-performance.md)にまとめている。

## 編集中に実行するテスト

Windows では[既存のビルド環境](build.md)で同じ Cargo の出力先を再利用する。`--lib`、`--bin`、`--test` でビルドする対象を選び、最後の名前で実行するテストを絞る。

| 変更点 | ローカルでの確認 | 期待する結果 |
| --- | --- | --- |
| 表示データ | `cargo test --locked -p laztty-display --lib` | Ghostty・PTY なしでセル範囲、WebView 配置、共有変数の更新と旧形式の読み込みを確認する |
| セッション通信 | `cargo test --locked -p laztty-wire --lib` | Windows・Ghostty なしで JSON/CBOR のバイト列、分割境界、セル差分・画像キャッシュの復元を確認する。実際の要求・応答と接続のテストは Windows の laztty 側に残す |
| APC と PTY 読み取り | `cargo test --locked -p laztty-core --lib webview_placement::tests` | 同じ制御列を不均等に分割しても、後続文字・配置・イベントが仕様に合う |
| Ghostty の APC とスナップショット | `cargo +nightly-2026-08-10 miri test --locked -p laztty-ghostty --lib checked_apc` と同コマンドの `bounded_writer` | 停止位置と消費バイトを検証し、スナップショット出力を上限以内に保つ |
| スクロール | `cargo test --locked -p laztty-core --lib fractional_scroll::tests` | 1/3 行相当の入力を3回与えると端数ゼロ。履歴端で捨てた移動量が反転時に残らない |
| ホイールの補間 | `cargo test --locked -p laztty-geometry wheel_curve` | サンプル間隔によらず同じ時刻に同じ位置になる。同じ方向の入力では速度が変わらず、目標を越えず逆にも動かない。毎秒 10 目盛り以上で回すと目盛りの合間も毎フレーム動く |
| 検索キャッシュ | `cargo test --locked -p laztty-core --lib search::regression` | 追記・リサイズ・履歴破棄後の一致本文と強調セルが新規検索と一致する |
| タブとペインの寿命 | `cargo test --locked -p laztty-session --lib` | 操作列を与えた後の生存 ID、所有タブ、選択と終了がモデルに合う |
| WebView 配置・クリック | `cargo test --locked -p laztty-geometry --lib surface::tests` と `cargo test --locked -p laztty --lib session_window::surfaces::layout::projection_tests` | 各ピクセルがウィンドウ・ペイン・WebView のすべてに入る時だけ hit し、ローカル座標が合う |
| VT セル・カーソル | `cargo test --locked -p laztty-core --lib common_vt_recordings` | 共通 VT の文字とカーソルが保存した期待値に一致する。fixture を変えたら独立エミュレータでも `uv run tools/check_vt_reference.py` を実行する |
| 通知の集約・再通知 | `cargo test --locked -p laztty --test output_wake_loom` | 子の終了と drain が競合しても、今回または次回の通知で終了を観測できる |
| クリップ矩形 | `cargo test --locked --manifest-path fuzz/Cargo.toml --test corpus` | 保存した入力を製品の座標計算へ通し、矩形の内外・変換の性質を検算する |
| ペイン移動 | `cargo test --locked --manifest-path fuzz/Cargo.toml --features session --test corpus replays_pane_navigation_corpus` | 分割・リサイズ・フォーカス・終了後、各ペインの上下左右の移動先がセルを埋めた参照モデルに合う |
| ポインターの転送先 | `cargo test --locked -p laztty --bin laztty host::pointer::input::routing` | ドラッグ中や WebView が重なる場合の優先順位を守り、非アクティブペインのホイールでフォーカスを奪わない |
| OSC 7577 の操作列 | `cargo test --locked --manifest-path fuzz/Cargo.toml --features terminal-streams --test corpus replays_resume_stream_corpus` | 一括受信、多分割、1バイトずつで、報告・画面・応答が一致することを確認する |
| APC の操作列 | `cargo test --locked --manifest-path fuzz/Cargo.toml --target-dir target --features apc-stream --test corpus replays_apc_stream_corpus` | 保存した操作列を一括入力と分割入力で再生し、セル、配置、カーソル、返信を照合する。作業中の Cargo 出力を再利用できる |

生成テストが失敗したら縮小後の入力と seed を記録し、重要な反例は小さい固定テストや corpus としてコミットする。VT の比較範囲は同じ端末サイズでの上書き・折り返し・スクロール領域の可視文字とカーソル。Orzma の配置や、エンジン固有の履歴長には laztty の仕様上の期待値を使う。

## セッションの状態遷移

[Tokimori](https://docs.rs/tokimori/0.6.0/tokimori/) で [3 件のセッションテスト](../crates/laztty/tests/session_models.rs) を実行する。通常の Cargo テストと同じ開発依存を使う。

```sh
cargo test --locked -p laztty --no-default-features --test session_models -- --nocapture
```

| モデル | 探索する順序と守る条件 |
| --- | --- |
| remote_attach | 1 窓の 2 回の接続試行で SSH と QUIC がチケットを重複消費せず、古い接続の解放や描画が新しい接続を壊さない |
| program_resume | 凍結中に新しい承認を受け付けず、2 窓で同じ候補を同時に予約しない。候補を消費し、凍結していないことを確認した時だけ、プログラムか代替シェルの起動を合計 1 回まで許可する。確認後からプロセス生成までの凍結は対象外 |
| workspace_writer | 初回保存成功後の 2 世代の保存と削除・終了保存の再試行で、古い再試行を残さず、削除と終了保存を途中で切り替えない。終了処理開始後に通常保存でディスクの状態を変えない |

[Runtime quality](../.github/workflows/runtime-quality.yml) の Ubuntu ジョブが 3 件を実行する。[サーバーの遷移](../crates/laztty/src/session_transitions.rs) と [描画完了の判定](../crates/laztty/src/remote_display.rs) は本番と同じソースをコンパイルする。テストは通信・保存の成否や実行順を列挙し、到達状態と遷移前後の条件を独立に検査する。状態の違反では反例の操作列を確認する。探索範囲が意図せず縮むのを防ぐため、到達状態数の下限も検査する。実際の通信、ロック、ディスク、描画やプロセス生成は Windows のテストで別途確認する。

## テストが誤りを検出できるか

コア側の Rust コード、依存関係、関連する検査設定の変更時は [追加の変異検査](../.github/workflows/extended-mutations.yml) が `activate`、`clear_immediately`、`reset`、`unhook`、`count` を検査する。固定範囲ではビルド可能な変異の生存を許さない。各対象は `python tools/check_quality_mutants.py session` の最後の引数を `cursors`、`control`、`search` に替えて再現できる。

同じジョブで `python tools/check_quality_mutants.py diff --base <SHA> --limit 6` を実行し、コア・Ghostty・セッション・幾何計算の変更行に重なる変異を最大 6 件調べる。週次・手動の全検査では `explore --limit 30` で追加対象のファイルを広く調べる。探索範囲の生存は警告とし、固定範囲の集計には混ぜない。選択結果とログは `changed-lines-<SHA>` 成果物を参照する。

Orzma v2 は通常の 6 件の探索とは別に、`orzma_v2/` と `ghostty/orzma.rs` の製品コード変更行を全件検査する。テストだけを変える PR や、変異検査の設定を変える PR では、同じ範囲の製品コード全体を再検査する。CI は 4 台に分け、ローカルでは `python tools/check_quality_mutants.py orzma-diff --base <比較元SHA>` で通し、必要なら `--shard 0/4` のように分担できる。cargo-mutants 27.1.0 と cargo-nextest 0.9.152 を使う。基準版はコアの全単体テストを通す。変異版は実際のテスト失敗をログで確認し、タイムアウトは捕捉に含めない。生存を許すのは [同等と説明できる変異](../tools/orzma_mutant_equivalents.json) に完全一致した場合だけ。

キー列は Linux で `kani --output-format terse crates/laztty/src/keyboard/replay.rs`。3 打鍵までの保留中の最長一致、途中で不一致になったキーの再判定、タイムアウト、Lua が nil に相当する結果を返したときの再送を、独立した参照結果と照合する。別の証明は 3 個までの物理イベントの順序と内容を検査する。証明は Windows と共通の状態遷移が対象で、Windows の入力取得・IME・実際の Lua 呼び出し・PTY 符号化は対象外。これらの配線はネイティブテストと配布版のデスクトップ E2E で確かめる。

Unicode マーカーの証明は `cargo kani --manifest-path crates/terminal-core/kani/Cargo.toml -Z stubbing`。ID と座標表は全値、表示矩形は小さなグリッドですべてのパターンを検証する。Windows の画面側は `python tools/check_orzma_apc_windows.py <laztty.exe> <出力先> --unicode` で、登録だけでは表示されず、マーカー後に描画され、削除で消えることを確認する。

`cargo-mutants` はまず変更していない状態でテストを通し、実装に変異を1件ずつ入れて同じテストを繰り返す。例えば `cargo mutants --list -p laztty-core -f crates/terminal-core/src/fractional_scroll.rs --re '\bscroll_position\b'` で対象を列挙できる。ローカルでテストしたい1件を選ぶか、下記の CI でまとめて実行する。

結果は `caught`、`missed`、`timeout`、`unviable` ごとに読む。生き残った変異は、利用者から区別できる入力があれば回帰テストにする。等価なら成立する条件を記録する。ビルドやテストのタイムアウトにはログと無変異時の所要時間を使う。別 crate の変異をホストのテストで調べる場合、同じ SHA の無変異ホストでも対象テストを実行する。[cargo-mutants の判定](https://mutants.rs/using-results.html)

## CI の使い分け

`window-geometry` または `quality.yml` の変更では Linux の `Prove window geometry` が必須になる。
Linux で `cargo install --locked --version 0.68.0 kani-verifier`、`cargo kani setup`、
`cargo kani -p laztty-geometry` の順に実行すると同じ証明を再生できる。整数座標のクリップ、
ヒットテスト、飽和、固定個数のペインの余白を対象とし、浮動小数点の半径とスクロール曲線は
`cargo test --locked -p laztty-geometry` のプロパティテストで検査する。

### セッションの証明と操作列

- Linux で同じ Kani をセットアップ後、`kani --output-format terse tools/kani_session.rs` を実行する。差分の参照行と破棄行、停止済み自動ワークスペースの保持順位・猶予・マーカー再照合、ドラッグの向きと速度上限、端数スクロール時の先頭行を検証する。順位付け、ロック、実ファイルの削除、OS の入力経路は証明に含まれない。時刻はミリ秒、順位は 0 始まり。ポインターは正のセル高、行選択は非負の符号付き 32 ビット範囲の Y と 1 セル未満のずれを前提とする。
- `cargo test --locked --manifest-path fuzz/Cargo.toml --features session --test corpus replays_session_wire_corpus` で分割読み取り、途中切断、古い基準・壊れた差分の拒否、完全フレームによる復帰、画像の再利用を確認する。セルは JSON と CBOR、画像は CBOR で転送する。通常 PR は保存入力を再生し、定期・手動の Runtime quality では `cargo +nightly fuzz run --features fuzzing,session session_wire -- -max_len=32 -runs=5000` 相当の探索を追加する。
- Windows で `cargo test --locked -p laztty --lib -- link_actions_follow async_action_batches` を実行する。リンクの応答・取消・期限と、複数のペインで待機した TypeScript ハンドラーが順に完了したときの送信先を照合する。

### Windows の実行環境を使う検査

ソース上で `#[ignore]` を指定したテストは `python tools/test_inventory.py` で列挙する。CI の計画時に未分類・重複・消えた宣言があれば失敗する。実行結果は各ジョブで確認する。[実行区分と手動検証](test-inventory.md)

Windows のビルド環境で `python tools/check_windows_native.py` を実行すると、ペインの輪郭と透過、画像のクリップとキャッシュを DX12 の描画結果から検査し、実際のクリップボードと OLE ドロップも確認する。`--external` は固定した Neovim、Nushell、bat を一時ディレクトリに展開し、ConPTY への入力・貼り付け・割り込み・配色を追加検査する。対象テストの名前を一件ずつ照合し、対象ゼロや一部の未実行も失敗とする。

### ジョブの選択

各 PR の Windows `check` はワークスペースの fmt・Clippy・通常テスト・履歴 workload と、配布 ZIP の Scoop インストールを確認する。Rust 品質ワークフローは差分から必要なジョブを選び、選んだジョブがすべて成功したことを `check` に返す。ガイドやそのビルド設定が変わる PR では、Pages 公開時と同じ Zensical ビルドを実行する。変更に必要なジョブがスキップされたときも検査は失敗する。広い探索や計装ビルドは別ジョブで実行する。

Windows のホスト・端末・セッション・描画・WebView、配布ビルド、または実画面検証を変更する PR とマージキューでは、`Desktop E2E` も `check` に必要になる。実行するかどうかは Windows ワークフローの `Plan desktop E2E` が変更パスから決め、品質ワークフローの完了を待たずに `distribution` の直後に始まる。同じ実行の `windows-x64-fixture-not-release` から署名付きの分離版 ZIP を取得し、専用デスクトップでホイールと WebView のクリック座標を確認する。通常起動と既存セッションへの再接続では、左右にフォーカスを切り替えて、選んだペインの ConPTY 子プロセスだけがキーを受け取ることを照合する。結果と画像は `windows-desktop-e2e` 成果物に残る。

```powershell
gh workflow run windows.yml --ref dev -f suite=windows
gh workflow run windows.yml --ref dev -f suite=quality
gh workflow run windows.yml --ref dev -f suite=quality -f quality_check=mutation
gh workflow run windows.yml --ref dev -f suite=quality -f quality_check=extended-mutations
gh workflow run windows.yml --ref dev -f suite=quality -f quality_check=host-coverage
gh workflow run windows.yml --ref dev -f suite=runtime
```

- [Rust quality](../.github/workflows/quality.yml) は mutation の対象・結果、Rust のカバレッジ、Windows 依存グラフの advisory・ライセンス・取得元、Rust 側コールバックの Miri 検査を扱う。カバレッジで到達していない場所を調べ、到達済みの条件で誤答を見逃す場合は変異と期待値を調べる。
- すべての PR とマージキュー、`main` への統合で、端数スクロール・APC の入力進捗を Ubuntu 1 台、`laztty-geometry` の WebView 配置・ポインター判定・グリッドのクリップを Ubuntu 1 台で並列検査する。各ジョブは無変異の単体テストを実行し、続いて割り当てられた変異をすべて検査する。対象は `scroll_position`、`ApcWrite::checked`、`place_surface`、`pointer_in_viewport`、`clip_grid`。全ジョブの成功が必要で、ビルド可能な対象変異が生き残るとチェックが失敗する。変異ごとの差分と実行ログは各ジョブの成果物に残る。
- `dev` への push では、マージされた PR の Windows ワークフローが成功し、検査した仮マージと実マージの両親・Git ツリーが一致した場合、PR の Rust quality の結果を再利用する（`Cargo.toml`・`Cargo.lock`・`.cargo/config(.toml)`・ツールチェーン・`.github/actions/ghostty-vt/` を変更した場合のみ、`coverage` と `host-coverage` を再実行する。このうち `dev` でビルドキャッシュを保存するのは Windows 側だけ）。ベースの変更や前の結果を確認できない場合は通常の検査を実行する。採用した run は Resolve source commit のサマリーに表示する。品質ハーネス変更時の Ubuntu 時間計測は push 固有のため別途実行する。
- 編集中は `uv run tools/check_quality_mutants.py scroll --mode sample` で代表的な変異を試せる。描画領域をまとめて調べるには `geometry`、対象を選ぶには `webview` または `grid` を指定する。`cargo-mutants 27.1.0` が必要で、`--in-place` は CI の使い捨てチェックアウトで使う。ローカルでも全候補を実行するには `--mode full` を指定する。
- Windows のワークスペース保存は同じビルド環境で `uv run tools/check_quality_mutants.py workspace --mode sample` を使う。世代間の整合性検証を省く変更、ペイン ID と再開候補 ID の比較をそれぞれ反転する変更の計 3 件をローカルで検査する。使い捨ての作業ツリーで `--in-place` を指定する場合、ビルド先も他の作業ツリーと分けて、変異を含んだバイナリを通常の検証で再利用しないようにする。
- Windows の復旧処理は `uv run tools/check_quality_mutants.py recovery` で、可視タブの判定、起動の再試行、閉じたペインの除外を検査する。`--mode sample` で代表的な 3 件に絞れる。実ウィンドウの確認には `uv run --script tools/check_workspace_recovery_windows.py` を使う。
- Windows の `resume-mutations` ジョブは `debug` と同じ依存キャッシュを読み、独立したランナーで並列に動く。両方の成功を `check` で要求する。復旧失敗時の候補保持テストを nextest で優先してから他のテストを進める。`python tools/check_quality_mutants.py program-resume --mode sample --in-place` を実行する。候補が保存されない、破棄に応答しても処理しない、保存結果を別の状態に適用する、破棄済みの候補を復活させる、の 4 件を対象とする。2 ファイルの候補を照合し、正常版を 1 回検証してから 4 件すべての検出を要求する。手元で実行する場合は `--in-place` を外す。
- 通常起動の検査は `uv run --script tools/check_ordinary_launch_windows.py`。作業ディレクトリと環境の異なる 2 つの自動命名セッションで、GUI の強制終了後に同じ子プロセスへ接続できることを確認する。
- [Orzma v2 の Windows 検査](../tools/check_orzma_apc_windows.py)では、配布用 ConPTY を通した APC 応答・描画・ページ内クリック・削除を検査する。共有サーバーでも同じ登録・配置・仮想配置で同じ WebView を受信することを、ローカルと SSH ブリッジの接続で比較する。端末内での親子配置・スクロール・代替画面は端末コアでも検査する。
- Desktop E2E の CI は GitHub ホストの Windows ランナー専用。標準ユーザーを一時的に作成するため、自己ホストのランナーではアカウント作成前に復旧試験が失敗し、必須の `check` も通らない。手元の通常権限での検証には以下のスクリプトを使う。
- Desktop E2E では `uv run --script tools/check_program_resume_windows.py --binary <展開したlaztty.exe>` を実行する。CI では `--managed-server` で同じジョブ内にサーバーを起動し、PID とビルドを照合する。管理者権限のランナーでは `ask` と `off` の両方で実子に報告用の環境変数が渡らず、GUI 再接続後も同じ子に入力でき、保存データが作られず復旧を明示的に拒否することを確認する。通常権限の Windows では署名付き報告、削除、再登録、停止後の復旧、保留、キャンセル、明示的な破棄、シェルの応答まで実行する。実際に通った経路は `program-resume/*/result.json` に残る。管理者権限での成功は通常権限での復旧試験の代わりにはならない。
- 通常権限の試験は同じ署名付きの分離版 ZIP を使って 4 台で並列に実行する。1 台でスクロールとペイン入力、ワークスペース、通常起動、WebView、Neovim を検証し、残り 3 台でプログラム復旧の全ケースを分担する。管理者の検査も別途実行する。`check` では全ジョブの成否と結果ファイルを確認し、`windows-desktop-e2e` にまとめる。手元で再現するには `uv run --python 3.13 --script tools/check_session_e2e.py <展開したlaztty.exe> target/session-e2e` を使う。出力先には毎回新しいパスを指定する。手元では通常権限の端末から起動する。CI は GitHub ホストランナー内に試験用の標準ユーザーを作り、実行後に削除する。サーバーと同じ非昇格の判定を通らなければ失敗する。PowerShell と Nushell での再開とシェルへの復帰、再開の取り消し、混在レイアウト、通常起動、ワークスペース復旧、オフライン WebView の描画とページ内クリックを確認する。CI はサーバーを先に起動するため、GUI からのサーバー起動は手元で `--managed-server` なしで確認する。最後に配布 exe とは別に Neovim プラグイン単体を ConPTY で検査する。CI のログは `standard-user/run.log` に残る。
- 通常権限で `uv run --script tools/check_program_resume_windows.py --binary <展開したlaztty.exe> --case mixed` を実行すると、アプリと通常シェルが混在する 2 タブ・3 ペインをまとめて検査できる。サーバーを強制終了して復旧し、表示中のシェルにはすぐ入力でき、隣のアプリは承認後、非表示タブのシェルはタブ選択後にそれぞれ一度だけ起動することを確認する。分割、ペイン ID、作業ディレクトリと空文字・日本語を含む引数を照合する。
- Windows の待機ペインでは、[通常ビルド](build.md)と同じ Ghostty 環境を準備し、`uv run tools/check_quality_mutants.py dormant --mode sample` を実行する。保存した作業先の有無、フォーカス通知、クリック先と文字入力の抑止を変える 5 件が対象。実際の子プロセスを使うため、対象は `laztty` のバイナリテスト。これはローカルの追加検査で、Ubuntu の既存の必須検査とは分ける。実ウィンドウでの確認は `uv run --script tools/check_dormant_window_windows.py` を使う。
- [Runtime quality](../.github/workflows/runtime-quality.yml) は Loom、固定 corpus と時間・回数を制限した fuzz 探索、Rust 側を計装した ASan を扱う。ネイティブ版の実呼び出し・描画・ConPTY に関わる変更には Windows 検証も実行する。Miri が通った範囲は、そのテストで実行された Rust コードに限る。
- 端末コアや Ghostty ラッパーの Rust コード・依存を変更した PR では、Miri が laztty の APC と出力上限を実行し、同じ固定版の libghostty-rs の割り当てとクリップボードなどのコールバックを検査する。Ghostty の ABI に関係する変更では、Windows の `debug` が同じビルド環境で固定版 C ヘッダーとの照合も実行する。各 PR、マージキュー、`main` への統合では、保存済みの描画領域、APC、OSC 7577、ペイン移動の corpus をすべて再生できたことを必須 `check` で確認する。
- GitHub の `schedule` は workflow 定義が既定ブランチの `main` に入った時点で有効になる。調べた対象は実行の SHA と成果物で確認する。

同じリポジトリのブランチから `cotrin8672` が開いた `dev` 宛ての PR は、Ready にすると自動マージの対象になる。PR の現在のコミットが最新の `dev` に対する必須 `check` を通過したら、ワークフローがマージする。CI やマージ条件を変更する PR は、差分を確認して手動で取り込む。

### 品質サマリー

Rust quality の `Quality summary` ジョブが、行カバレッジ、`cargo-mutants` の捕捉・生存数、認知的複雑度をひとつの表にまとめる。検査結果の合否は別ジョブで判定する。

PR とマージキューでは、ベースと検査対象で同じ解析器を使う。認知的複雑度が 25 を超え、かつ関数が新規か以前より増えた場合は失敗する。15 超は引き続き報告する。

同じファイル内では修飾名で照合する。別ファイルへの移動も、同じクレートの `src/` 内で型名を含む修飾名が両方の版に各 1 件だけなら移動元と比較する。移動と同時に 40 から 30 に改善した場合は通り、41 に増えた場合は失敗する。元を残したコピー、改名、移動元を特定できない同名関数、別クレートへの移動は新規扱いになる。

ローカルでは同じ版の解析器でベースと検査対象を計測する。次の例では比較対象のコミットを `../base` にチェックアウトしておく。

```sh
python tools/quality_complexity.py ../base target/quality/base-complexity.json
python tools/quality_complexity.py . target/quality/complexity.json --compare target/quality/base-complexity.json
```

Windows の `debug` は[テストの棚卸し](test-inventory.md)に従い、通常ビルドで列挙したテスト名と実行結果を照合する。実行対象と結果の一覧は `windows-test-execution` 成果物に保存する。

Windows のカバレッジ検査では `cargo test --workspace`（統合テストを含む）が生成した通常の実行ファイルを使い、同じ計装でセッションとペイン入力の E2E を実行する。直接起動時とセッション再接続後に、右ペインへのホイールで左のキー入力先が変わらないこと、クリックで入力先が左右に切り替わることを、画面の表示と両方の ConPTY の受信内容で確認する。配布 ZIP の Desktop E2E でも同じ操作を行う。配布版の実行は計装の対象外。 短時間で終了する子プロセスが初期化途中の計測ファイルを残さないように、LLVM の連続記録では同じバイナリのカウンターを共有する（`%m`）。破損した記録があれば結合に失敗する。配布 ZIP の Desktop E2E は、別の最適化した `fixture` ビルドを使う。

PR とマージキューでは、ベースから追加・変更した Rust の実行可能行と LCOV を照合する。複雑度と同じ規則でテスト専用のファイルと領域を除く。クレートごとに判定し、別のクレートの通過行で相殺しない。下限はホストで 61%、描画で 71%（ペイン入力の E2E を含む実績 72.93%）、ほかはプロジェクト目標の 80%。1行で20ポイントを超えて変動する5行未満は報告だけ行う。未通過行は PR と成果物の `changed.json` で確認できる。

計測漏れは行数にかかわらず失敗とする。ただし LLVM は、別ファイルを指す `mod name;` と `use`（再エクスポートを含む）だけのファイルを LCOV に出力しないことがある。同一クレートの製品コードに計測行があり、ファイル全体がこれらの宣言だけと確認できた場合は「実行可能行なし」と報告する。通過行には数えない。関数、インラインモジュール、マクロ呼び出しや判別できない構文を含むファイルはこの扱いにしない。

Windows の LCOV 出力と複雑度の計測を並行して実行し、`Check changed Rust lines` で両方の結果を使う。複雑度と同じ規則で特定した移動元と移動先の関数を行単位で比較し、内容が一致する行だけを変更行から除く。移動時に編集・追加した行は引き続き検査する。除いたソース行数と移動元は `changed-coverage-<SHA>` 成果物の `changed.json` に残す。全体のカバレッジには移動した行も含む。

ローカルでは計装版の `laztty.exe` と配布用 ConPTY を同じディレクトリに置き、Pillow と psutil を使える Windows 環境で `python tools/check_coverage_panes.py <ディレクトリ> --output target/quality/panes` を実行する。上記 2 件の複雑度レポートと検査対象の LCOV 出力を用意し、検査対象の HEAD で `python tools/check_changed_coverage.py coverage.info --base <SHA> --complexity-dir target/quality --output changed.json --enforce` を実行すると同じ下限を検査できる。

- **PR:** `dev` の最新の記録と比べた差を PR コメントに書く。コメントは PR ごとに1件で、push のたびに書き換える。同じ表はジョブの要約にも残る。複雑度は PR の仮マージとその `dev` 側の親を同じ実行で計測し、上がった関数と新しく 15 を超えた関数を挙げる。書き込み権限を持つのは Windows ワークフローの `Post the quality summary` だけで、このジョブはリポジトリのコードを実行しない。フォークからの PR は読み取り専用のトークンになるため、コメントを書かずジョブの要約だけに残す。
- **`main`:** 統合のたびに [品質サマリーのページ](https://cotrin8672.github.io/laztty/quality/) をガイドと一緒に公開する。カバレッジと下限、複雑度の分布、変異テスト、Kani の証明ハーネス数、Miri のテスト件数、ソース内の proptest 性質数、依存関係、履歴検索の計測結果に加え、直近の Runtime quality の定期・手動実行を分けて ASan、Loom、corpus、fuzz の件数・実行回数・異常有無を表示する。最近の Windows 実行で実際に配布 ZIP を検査した Desktop E2E の結果も今回のジョブと区別して示す。未実行・スキップ・記録の取得失敗は合格扱いにしない。
- **計測しなかった指標:** 差分から選ばれなかったカバレッジや変異のジョブは、前回の記録の値を引き継ぎ、計測したコミットを添えて表示する。`dev` への push では、マージした PR の記録を先に引き継ぐ。記録は `quality-summary` 成果物として 90 日保存する。
- **CI キャッシュ**　品質ページの「CI キャッシュ」に、リポジトリ全体の使用量（GitHub API の集計値）と、直近の PR の Windows CI に含まれる Linux・Windows の Cargo 復元結果を表示する。完了した直近 20 件のうち初回で成功・失敗した最大 5 件を対象にする。完全一致と代替キーによる部分一致を復元成功とし、明示的なミスを分母に加える。所要時間はヒットから展開成功までの中央値で、依存の再構築は含まない。ログ取得失敗・中断はミスに数えない。集計値と実行 ID は `latest.json` の `history.cache` に残り、検査の合否には使わない。
- **複雑度:** [rust-code-analysis](https://github.com/mozilla/rust-code-analysis) の固定コミットを CI でビルドし、`crates/` のテスト以外の関数を数える。ビルド結果は `dev` と `main` でキャッシュする。ローカルでは `python tools/quality_complexity.py . out.json --cli path/to/rust-code-analysis-cli` で同じ集計ができる。
- **プレビュー:** 各実行の `quality-page-preview` 成果物に、その実行の値で作ったページが入る。

### 依存関係の更新

[Renovate](../.github/renovate.json) は Cargo と GitHub Actions の更新を週次で調べ、候補があれば `dev` 宛てに PR を作る。取り込みはレビュー後に手動で行う。GitHub App の対象にリポジトリが含まれ、設定が既定ブランチの `main` に入ると更新 PR が有効になる。

Cargo の互換性を保つ minor・patch 更新は1つの PR にまとめる。0.x の minor 更新や major 更新など、Cargo のバージョニング上で破壊的な更新は個別の PR で確認する。ただし `windows` と `windows-core` は WebView2 や Rune と共通の COM 型を使うため、破壊的な更新は Dependency Dashboard 上でまとめて承認待ちにする。

Rune の更新では、Renovate が `rune`、`rune-gpu`、`rune-vector`、`rune-psychoscript` を同じ `rev` に揃えて1つの PR にまとめ、Dependency Dashboard の承認を必須にする。レビューでは両方が同じ `rev` を指し、`Cargo.lock` 上で Rune 由来の依存が解決されていることを確認し、`Desktop E2E` を含む既存の Windows `check` の通過を必須にする。`winit` はウィンドウ移行まで従来の Rune フォーク版（`0.30.13`）を `[patch.crates-io]` で固定し、独立した更新の対象にしない。

Orzma（`orzma_webview_host`）は独立した更新 PR が作成される。レビューではローカルの `orzma_vt` アダプターとの互換性を確認する。

Zig と同梱 ConPTY は、それぞれバージョンと公式配布物の SHA-256 を同じ PR で更新する。

## 行カバレッジの目標

Windows のワークスペース、Windows ホスト、Linux のコア・Ghostty ラッパー・セッションはそれぞれ **80%以上** を目指す。分母は各ターゲットで LLVM が計測した `crates/*/src` 配下の実行可能行、分子はそのうち1回以上実行した行。ワークスペース全体は行数を合算し、ホストは `crates/laztty/src` を個別に集計する。異なる OS の結果は別々に読む。

必須の下限は Linux のコア・Ghostty・セッション・幾何計算の合計が 85%、Windows ホストが 61%、Windows ワークスペースが 71%。[ペイン入力の E2E を含む Windows の基準値](https://github.com/cotrin8672/laztty/actions/runs/49096057224/job/151023237313) はそれぞれ 62.59%、72.80%。対象のクレートが一つでも欠ければ失敗する。確認できる経路を増やしたら、複数の実測で安定性を確認して下限を引き上げる。変更した機能の正常系、失敗後の状態、境界値を優先し、ユーザーに影響する誤りを検出できる期待値を置く。

Rust の関連ファイルを変更した PR・統合および週次・手動の CI は、対象別のカバレッジをジョブの要約に表示し、HTML と JSON を成果物として保存する。ローカルでも `uv run tools/check_line_coverage.py host path/to/summary.json` の `host` を `core`、`workspace` に切り替えて同じ計測範囲と基準を適用できる。

## 配布候補

Windows の `windows-x64-fixture-not-release` 成果物から署名付きの分離版 ZIP と同じ run の Scoop manifest を取得し、対話デスクトップのある Windows 機で次を実行する。

```powershell
uv run tools/check_distribution_desktop.py path/to/laztty-windows-x64.zip --manifest path/to/laztty.json
```

入手した ZIP とロードした実体を照合し、両方向のホイール操作の中間フレームとクリック先を確認する。配布物の差し替え、表示のずれ、イベント転送のずれは別々の故障として記録する。[実画面の検証条件](validation.md)

## Rune グリッドの描画比較

同じ Windows 端末、電源設定、フォント、アダプターで変更前後を交互に実行する。ログのアダプター名を照合し、次の例の出力ファイル名は実行ごとに変える。

```powershell
$env:LAZTTY_GRID_SAMPLES = '200'
$env:LAZTTY_GRID_RGBA = Join-Path $env:TEMP 'grid-before.rgba'
cargo test --locked --release -p laztty-render --features gpu-audit --lib grid_replay -- --test-threads=1 --nocapture
Get-FileHash $env:LAZTTY_GRID_RGBA
```

`profile_grid` は 120×36 と 240×80 で各場面を6回慣らす。静止、点滅、1文字更新、原点移動、カーソル移動、行送り、色変更、全角、絵文字を測る。`BENCH` の列は列数、場面、試行番号、準備終了、送信終了、GPU 完了待ち終了。時間はすべて準備開始からの累積 ns で、実ウィンドウへの提示は含まない。プロセスを複数回起動して中央値と p95 を比較する。

`profile_pixels` はカーソル形状やセル属性を変えた64フレームの RGBA を連結し、指定があれば保存する。同じアダプターの変更前後でハッシュの一致を確認する。`LAZTTY_GRID_WARP` を設定すると画像比較だけがソフトウェア描画になる。通常の GPU に戻すときは環境変数を削除する。
