# Rust の変更を検証する

変更箇所ごとに、ユーザー操作、壊れると観測される結果、正しい値の根拠を決める。検査の選び方は[品質検証スキル](../.agents/skills/select-rust-quality-checks/SKILL.md)、実行時間と環境の選び方は[ローカルと CI の計測](quality-performance.md)にまとめている。

## 編集中に実行するテスト

Windows では[既存のビルド環境](build.md)で同じ Cargo の出力先を再利用する。`--lib`、`--bin`、`--test` でビルドする対象を選び、最後の名前で実行するテストを絞る。

| 変更点 | ローカルでの確認 | 期待する結果 |
| --- | --- | --- |
| APC と PTY 読み取り | `cargo test --locked -p laztty-core --lib webview_placement::tests` | 同じ制御列を不均等に分割しても、後続文字・配置・イベントが仕様に合う |
| Ghostty の APC とスナップショット | `cargo +nightly-2026-08-10 miri test --locked -p laztty-ghostty --lib checked_apc` と同コマンドの `bounded_writer` | 停止位置と消費バイトを検証し、スナップショット出力を上限以内に保つ |
| スクロール | `cargo test --locked -p laztty-core --lib fractional_scroll::tests` | 1/3 行相当の入力を3回与えると端数ゼロ。履歴端で捨てた移動量が反転時に残らない |
| 検索キャッシュ | `cargo test --locked -p laztty-core --lib search::regression` | 追記・リサイズ・履歴破棄後の一致本文と強調セルが新規検索と一致する |
| タブとペインの寿命 | `cargo test --locked -p laztty-session --lib` | 操作列を与えた後の生存 ID、所有タブ、選択と終了がモデルに合う |
| WebView 配置・クリック | `cargo test --locked -p laztty-geometry --lib surface::tests` と `cargo test --locked -p laztty --bin laztty host::webview::tests` | 各ピクセルがウィンドウ・ペイン・WebView のすべてに入る時だけ hit し、ローカル座標が合う |
| VT セル・カーソル | `cargo test --locked -p laztty-core --lib common_vt_recordings` | 共通 VT の文字とカーソルが保存した期待値に一致する。fixture を変えたら独立エミュレータでも `uv run tools/check_vt_reference.py` を実行する |
| 通知の集約・再通知 | `cargo test --locked -p laztty --test output_wake_loom` | 子の終了と drain が競合しても、今回または次回の通知で終了を観測できる |
| クリップ矩形 | `cargo test --locked --manifest-path fuzz/Cargo.toml --test corpus` | 保存した入力を製品の座標計算へ通し、矩形の内外・変換の性質を検算する |
| APC の操作列 | `cargo test --locked --manifest-path fuzz/Cargo.toml --target-dir target --features apc-stream --test corpus replays_apc_stream_corpus` | 保存した操作列を一括入力と分割入力で再生し、セル、配置、カーソル、返信を照合する。作業中の Cargo 出力を再利用できる |

生成テストが失敗したら縮小後の入力と seed を記録し、重要な反例は小さい固定テストや corpus としてコミットする。VT の比較範囲は同じ端末サイズでの上書き・折り返し・スクロール領域の可視文字とカーソル。Orzma の配置や、エンジン固有の履歴長には laztty の仕様上の期待値を使う。

## テストが誤りを検出できるか

`cargo-mutants` はまず変更していない状態でテストを通し、実装に変異を1件ずつ入れて同じテストを繰り返す。例えば `cargo mutants --list -p laztty-core -f crates/terminal-core/src/fractional_scroll.rs --re '\bscroll_position\b'` で対象を列挙できる。ローカルでテストしたい1件を選ぶか、下記の CI でまとめて実行する。

結果は `caught`、`missed`、`timeout`、`unviable` ごとに読む。生き残った変異は、利用者から区別できる入力があれば回帰テストにする。等価なら成立する条件を記録する。ビルドやテストのタイムアウトにはログと無変異時の所要時間を使う。別 crate の変異をホストのテストで調べる場合、同じ SHA の無変異ホストでも対象テストを実行する。[cargo-mutants の判定](https://mutants.rs/using-results.html)

## CI の使い分け

各 PR の Windows `check` はワークスペースの fmt・Clippy・通常テスト・履歴 workload と、配布 ZIP の Scoop インストールを確認する。Rust 品質ワークフローは差分から必要なジョブを選び、選んだジョブがすべて成功したことを `check` に返す。ガイドやそのビルド設定が変わる PR では、Pages 公開時と同じ Zensical ビルドを実行する。変更に必要なジョブがスキップされたときも検査は失敗する。広い探索や計装ビルドは別ジョブで実行する。

Windows のホスト・端末・セッション・描画・WebView、配布ビルド、または実画面検証を変更する PR とマージキューでは、`Desktop E2E` も `check` に必要になる。実行するかどうかは Windows ワークフローの `Plan desktop E2E` が変更パスから決め、品質ワークフローの完了を待たずに `distribution` の直後に始まる。同じ実行の `windows-x64` から配布 ZIP を取得し、専用デスクトップでホイールと WebView のクリック座標を確認する。通常起動と既存セッションへの再接続では、左右にフォーカスを切り替えて、選んだペインの ConPTY 子プロセスだけがキーを受け取ることを照合する。結果と画像は `windows-desktop-e2e` 成果物に残る。

```powershell
gh workflow run windows.yml --ref dev -f suite=windows
gh workflow run windows.yml --ref dev -f suite=quality
gh workflow run windows.yml --ref dev -f suite=quality -f quality_check=mutation
gh workflow run windows.yml --ref dev -f suite=quality -f quality_check=host-coverage
gh workflow run windows.yml --ref dev -f suite=runtime
```

- [Rust quality](../.github/workflows/quality.yml) は mutation の対象・結果、Rust のカバレッジ、Windows 依存グラフの advisory・ライセンス・取得元、Rust 側コールバックの Miri 検査を扱う。カバレッジで到達していない場所を調べ、到達済みの条件で誤答を見逃す場合は変異と期待値を調べる。
- すべての PR とマージキュー、`main` への統合で、端数スクロール・APC の入力進捗を Ubuntu 1 台、`laztty-geometry` の WebView 配置・ポインター判定・グリッドのクリップを Ubuntu 1 台で並列検査する。各ジョブは無変異の単体テストを実行し、続いて割り当てられた変異をすべて検査する。対象は `scroll_position`、`ApcWrite::checked`、`place_surface`、`pointer_in_viewport`、`clip_grid`。全ジョブの成功が必要で、ビルド可能な対象変異が生き残るとチェックが失敗する。変異ごとの差分と実行ログは各ジョブの成果物に残る。
- `dev` への push では、マージされた PR の Windows ワークフローが成功し、検査した仮マージと実マージの両親・Git ツリーが一致した場合、PR の Rust quality の結果を再利用する（`Cargo.toml`・`Cargo.lock`・`.cargo/config(.toml)`・ツールチェーン・`.github/actions/ghostty-vt/` を変更した場合のみ、`dev` キャッシュ更新のため `coverage` と `host-coverage` を実行する）。ベースの変更や前の結果を確認できない場合は通常の検査を実行する。採用した run は Resolve source commit のサマリーに表示する。品質ハーネス変更時の Ubuntu 時間計測は push 固有のため別途実行する。
- 編集中は `uv run tools/check_quality_mutants.py scroll --mode sample` で代表的な変異を試せる。描画領域をまとめて調べるには `geometry`、対象を選ぶには `webview` または `grid` を指定する。`cargo-mutants 27.1.0` が必要で、`--in-place` は CI の使い捨てチェックアウトで使う。ローカルでも全候補を実行するには `--mode full` を指定する。
- Windows のワークスペース保存は同じビルド環境で `uv run tools/check_quality_mutants.py workspace --mode sample` を使う。世代間の整合性検証を省く変更、ペイン ID と再開候補 ID の比較をそれぞれ反転する変更の計 3 件をローカルで検査する。使い捨ての作業ツリーで `--in-place` を指定する場合、ビルド先も他の作業ツリーと分けて、変異を含んだバイナリを通常の検証で再利用しないようにする。
- Windows の復旧処理は `uv run tools/check_quality_mutants.py recovery` で、可視タブの判定、起動の再試行、閉じたペインの除外を検査する。`--mode sample` で代表的な 3 件に絞れる。実ウィンドウの確認には `uv run --script tools/check_workspace_recovery_windows.py` を使う。
- Windows の待機ペインでは、[通常ビルド](build.md)と同じ Ghostty 環境を準備し、`uv run tools/check_quality_mutants.py dormant --mode sample` を実行する。保存した作業先の有無、フォーカス通知、クリック先と文字入力の抑止を変える 5 件が対象。実際の子プロセスを使うため、対象は `laztty` のバイナリテスト。これはローカルの追加検査で、Ubuntu の既存の必須検査とは分ける。実ウィンドウでの確認は `uv run --script tools/check_dormant_window_windows.py` を使う。
- [Runtime quality](../.github/workflows/runtime-quality.yml) は Loom、固定 corpus と時間・回数を制限した fuzz 探索、Rust 側を計装した ASan を扱う。ネイティブ版の実呼び出し・描画・ConPTY に関わる変更には Windows 検証も実行する。Miri が通った範囲は、そのテストで実行された Rust コードに限る。
- 端末コアや Ghostty ラッパーの Rust コード・依存を変更した PR では、Miri が laztty の APC と出力上限を実行し、同じ固定版の libghostty-rs の割り当てとクリップボードなどのコールバックを検査する。Ghostty の ABI に関係する変更では、Windows の `debug` が同じビルド環境で固定版 C ヘッダーとの照合も実行する。各 PR、マージキュー、`main` への統合では、保存済みの描画領域と APC の corpus が両方とも再生できたことを必須 `check` で確認する。
- GitHub の `schedule` は workflow 定義が既定ブランチの `main` に入った時点で有効になる。調べた対象は実行の SHA と成果物で確認する。

同じリポジトリのブランチから `cotrin8672` が開いた `dev` 宛ての PR は、Ready にすると自動マージの対象になる。PR の現在のコミットが最新の `dev` に対する必須 `check` を通過したら、ワークフローがマージする。CI やマージ条件を変更する PR は、差分を確認して手動で取り込む。

### 品質サマリー

Rust quality の最後の `Quality summary` ジョブが、行カバレッジ、`cargo-mutants` の捕捉・生存数、認知的複雑度をひとつの表にまとめる。報告だけのジョブで、数値が悪化しても CI は失敗せず、`check` もこのジョブを待たない。

- **PR:** `dev` の最新の記録と比べた差を PR コメントに書く。コメントは PR ごとに1件で、push のたびに書き換える。同じ表はジョブの要約にも残る。複雑度は PR の仮マージとその `dev` 側の親を同じ実行で計測し、上がった関数と新しく 15 を超えた関数を挙げる。書き込み権限を持つのは Windows ワークフローの `Post the quality summary` だけで、このジョブはリポジトリのコードを実行しない。フォークからの PR は読み取り専用のトークンになるため、コメントを書かずジョブの要約だけに残す。
- **`main`:** 統合のたびに [品質サマリーのページ](https://cotrin8672.github.io/laztty/quality/) をガイドと一緒に公開する。ページは最新の記録だけを統計として載せる。文章は置かず、状態の色が付いた主要な数字と、クレートごとの行カバレッジ、テストを通らない行の多いクレートとファイル、複雑度の分布と 15 を超える関数のクレート別の数、複雑な関数の表、変異テストの範囲ごとの結果をグラフで示す。ほかに、同じ実行の品質ジョブの結果、Windows の単体テストだけのカバレッジ、カバレッジの下限、cargo-deny の結果、履歴検索のテスト時間など、CI がすでに出している値も載せる。新しい計測は足さない。推移は残さない。
- **計測しなかった指標:** 差分から選ばれなかったカバレッジや変異のジョブは、前回の記録の値を引き継ぎ、計測したコミットを添えて表示する。`dev` への push では、マージした PR の記録を先に引き継ぐ。記録は `quality-summary` 成果物として 90 日保存する。
- **複雑度:** [rust-code-analysis](https://github.com/mozilla/rust-code-analysis) の固定コミットを CI でビルドし、`crates/` のテスト以外の関数を数える。ビルド結果は `dev` と `main` でキャッシュする。ローカルでは `python tools/quality_complexity.py . out.json --cli path/to/rust-code-analysis-cli` で同じ集計ができる。
- **プレビュー:** 各実行の `quality-page-preview` 成果物に、その実行の値で作ったページが入る。

### 依存関係の更新

[Renovate](../.github/renovate.json) は Cargo と GitHub Actions の更新を週次で調べ、候補があれば `dev` 宛てに PR を作る。取り込みはレビュー後に手動で行う。GitHub App の対象にリポジトリが含まれ、設定が既定ブランチの `main` に入ると更新 PR が有効になる。

Cargo の互換性を保つ minor・patch 更新は1つの PR にまとめる。0.x の minor 更新や major 更新など、Cargo のバージョニング上で破壊的な更新は個別の PR で確認する。ただし `windows` と `windows-core` は WebView2 や Rune と共通の COM 型を使うため、破壊的な更新は Dependency Dashboard 上でまとめて承認待ちにする。

Rune の更新では、Renovate が `rune` 本体とルート `Cargo.toml` の4件のパッチ（`wgpu-hal`、`naga`、`winit`、`parley_engine`）を5件揃ったときだけ1つの PR にまとめ、Cargo が `Cargo.lock` を更新する。レビューでは5件すべてが同じ `rev` を指し、`Cargo.lock` 上で4件とも Rune 由来で解決されていることを確認し、`Desktop E2E` を含む既存の Windows `check` の通過を必須にする。

Orzma（`orzma_webview_host`）は独立した更新 PR が作成される。レビューではローカルの `orzma_vt` アダプターとの互換性を確認する。

Zig と同梱 ConPTY は、それぞれバージョンと公式配布物の SHA-256 を同じ PR で更新する。

## 行カバレッジの目標

Windows のワークスペース、Windows ホスト、Linux のコア・Ghostty ラッパー・セッションはそれぞれ **80%以上** を目指す。分母は各ターゲットで LLVM が計測した `crates/*/src` 配下の実行可能行、分子はそのうち1回以上実行した行。ワークスペース全体は行数を合算し、ホストは `crates/laztty/src` を個別に集計する。異なる OS の結果は別々に読む。

Linux のコア・セッション・幾何計算（`laztty-core`、`laztty-ghostty`、`laztty-session`、`laztty-geometry`）は既に 80% 以上に到達しているため、80%を必須にする。Windows ホストは 4,891 / 14,216 行（34.40%）から開始する。目標に達するまで現在の下限を守り、テストで確認できる経路を増やしたら、再計測して下限を引き上げる。優先するのは変更した機能の正常系、失敗後の状態、境界値。HTML で未実行行を探し、テストにはユーザーに影響する誤りを検出できる期待値を置く。[コア・セッションの初期値](https://github.com/cotrin8672/laztty/actions/runs/48018802317) · [ホストの初期値](https://github.com/cotrin8672/laztty/actions/runs/48015729405)

Windows ワークスペース全体の初回（当時6クレート構成）は 15,464 / 30,426 行（50.82%）だった（現行ワークスペースは `composition-probe` や `surface-ipc` を含む8クレート構成）。下限を50.8%に設定し、ホストは別に34.40%を維持する。80%を目指す際には、コアだけで全体を押し上げず、ホストの未実行経路も HTML で確認する。[ワークスペース全体の初期値](https://github.com/cotrin8672/laztty/actions/runs/48022675293/job/147327493186)

Rust の関連ファイルを変更した PR・統合および週次・手動の CI は、対象別のカバレッジをジョブの要約に表示し、HTML と JSON を成果物として保存する。ローカルでも `uv run tools/check_line_coverage.py host path/to/summary.json` の `host` を `core`、`workspace` に切り替えて同じ計測範囲と基準を適用できる。

## 配布候補

Windows の `windows-x64` 成果物から ZIP と同じ run の Scoop manifest を取得し、対話デスクトップのある Windows 機で次を実行する。

```powershell
uv run tools/check_distribution_desktop.py path/to/laztty-windows-x64.zip --manifest path/to/laztty.json
```

入手した ZIP とロードした実体を照合し、両方向のホイール操作の中間フレームとクリック先を確認する。配布物の差し替え、表示のずれ、イベント転送のずれは別々の故障として記録する。[実画面の検証条件](validation.md)
