# 実装方針

## ブランチと CI/CD

- 長期ブランチは `dev` と `main` の2本。`dev` は次のリリースに向けた開発の起点・統合先。`main` は GitHub の既定ブランチで、配布の基準とする。両ブランチへの変更には PR と GitHub Actions の必須チェック `check` の成功が必要。PR は最新のベースを取り込んで検査する。
- 作業前に `git status -sb` とリモートの先端を確認する。通常開発は `git fetch origin` 後に `git switch --no-track -c codex/<topic> origin/dev` で始め、`--base dev` の PR で `check` を通してマージコミットで取り込む。小さな変更も同じ手順で取り込む。
- 通常リリースでは、`dev` → `main` の PR で `check` を通し、マージコミットで取り込む。出荷候補を固定したまま `dev` で次の開発を進める必要がある場合は、候補の `dev` コミットから一時的なリリース用ブランチを切り、そのブランチから `main` 宛ての PR を作る。
- 公開版を次の通常リリースより先に修正する場合は、最新の `origin/main` から `codex/hotfix-<topic>` を切る。`main` 宛ての PR で `check` を通して取り込み、パッチ版を公開する。
- 公開リリースを依頼されたときは、[分離版の手順](docs/session-server/split-release.md)に従い、`crates/laztty/Cargo.toml` の版とリリースノートを揃えたうえで `main` に入れる。`vX.Y.Z` のタグは利用者が `main` の先頭に push し、[リリースのワークフロー](.github/workflows/release.yml)が組み立て、署名（`laztty-release-signing` の承認が必要）、Scoop の検査、公開、[laztty-packages](https://github.com/cotrin8672/laztty-packages) の `bucket/laztty.json` の更新までを行う。タグの push と署名の承認は利用者に任せる。[ビルド手順](docs/build.md)
- リリース・緊急修正・Scoop 更新で `main` が進んだら、最新の `origin/dev` から同期用ブランチを切って `origin/main` をマージする。`dev` 宛て PR で `check` を通し、履歴を保って取り込む。
- Windows CI は PR、マージキュー、`main` への push、`v*` タグ、手動実行で起動する。画面テストに使った分離版の ZIP は `windows-x64-fixture-not-release` 成果物にある。使い捨て鍵で署名した検査用で、公開しない。[Windows CI](.github/workflows/windows.yml)
- PR・マージキュー・`main` への統合では `check` が `debug`（fmt・Clippy・テスト・履歴検索）、`distribution`（署名付き分離版・Scoop）、Rust の品質検査、保存済み corpus の再生、対象変更時のガイドビルドを集約する。CI 定義・カバレッジ下限・検査の期待値を変更する PR は、人が判定内容の差分を確認してマージする。すべての PR と `main` への push で端数スクロール・APC の入力進捗・描画領域の全対象変異を独立したランナーで検査する。`dev` への push は検査済み PR と同じ両親・ツリーのマージなら成功結果を再利用し、それ以外は通常どおり検査する。依存ビルドは検査ごとにキャッシュする。PR のキャッシュは他の PR から使えないため、保存は `dev` と `main` で行い、PR は復元だけ行う。テストは毎回対象 SHA で実行する。失敗時は最初に失敗したステップと変異の差分を調べる。[実行手順](docs/quality.md)

## 依頼に応じた開発手順

新機能は調査結果を実装へ引き継ぐ。調査のみ・レビューのみの依頼は、その工程の成果を返す。小さな変更は該当する手順だけを使う。

| 作業の入口 | 開く手順 | 次に渡すもの |
| --- | --- | --- |
| 新機能・既存機能の置き換え | [既存実装を調査する](.agents/skills/survey-existing-implementations/SKILL.md) | 現行経路、固定版の API と出典、自前で補う範囲、利用者の操作での合格条件 |
| 方針が決まり実装を始める | [設計を実装に移す](.agents/skills/implement-from-design/SKILL.md) | 通常の入口につながった変更と、維持した既存動作の確認結果 |
| Rust の変更に合う検証を選ぶ | [Rust の品質検証を選ぶ](.agents/skills/select-rust-quality-checks/SKILL.md) | 故障ごとの合格条件、実行範囲と頻度、[現行の検証手順](docs/quality.md)に沿った結果 |
| 新しいテストの要否を判断する、既存テストを棚卸しする | [テストの必要性を判断する](.agents/skills/review-test-value/SKILL.md) | 追加・維持・統合・置換・削除の判断と、その後も検出できる回帰の根拠 |
| 複数担当で実装を進める | [作業を分担して統合する](.agents/skills/coordinate-implementation/SKILL.md) | 所有範囲と依存順、統合する版、同じ候補での検証結果 |
| 機能の同等性や実装の穴を調べる | [実装を監査する](.agents/skills/audit-implementation-gaps/SKILL.md) | ユーザーに影響する差分、その根拠と修正順 |
| 以前より遅い、最適化の効果を知りたい | [性能退行を切り分ける](.agents/skills/investigate-performance-regressions/SKILL.md) | 同条件の基準値と変更後の値、改善した経路と残るコスト |
| 混在した変更をコミットし統合する | [変更を分割して統合する](.agents/skills/split-and-integrate-changes/SKILL.md) | 追跡可能なコミット列、対象ブランチとリモートの状態 |
| GitHub Actions に失敗・取消・警告が出た | [CI の原因を特定する](.agents/skills/triage-github-actions/SKILL.md) | 対象 SHA と最初の失敗、修正を検証した run |

担当は手順の前提が現行実装と食い違ったら、実際の入力・結果を根拠に該当手順を直す。手順の正本は `.agents/skills/` に置き、他プロジェクトで使う個人インストールにも更新を反映する。

独立レビューには Claude Code から **Opus 5.5** を呼び出せる。例として `rtk proxy claude -p --model claude-opus-5-5 --output-format json "この差分のテストで見逃す状態遷移を確認して"` を使う。レビュー結果は JSON の `result`、使用モデルは `modelUsage` のキーで確認する。Antigravity CLI（`agy`）で Gemini に頼む場合は [agy で独立レビューを頼む](.agents/skills/review-with-antigravity/SKILL.md) の手順を使う。

## Rust の実装

ローカルで関数本体を繰り返し編集するときは、導入済みなら [Carnage Driver](docs/carnage.md) で差分を型検査する。未導入時や起動できないときは通常の Cargo を使う。最終確認・テスト・CI・配布ビルドには従来の Cargo の手順を使う。

Rust の機能追加・変更に着手する前に、必ず既存クレートで要件を満たせるか調べる。まず設計で採用したクレートと現在の依存関係の API を確認し、不足があれば他の既存クレートも調べる。要件を満たす既存実装を使い、自前コードは不足部分に限る。自前で実装する場合は、調べた候補と、そのままでは満たせない要件を説明する。

Ghostty の端末処理では型付きの安全な操作を使う。FFI 境界を変更するときは、固定版の C ヘッダーで出力型、借用の有効期間、解放順、コールバック中に許される操作を確認する。別バージョンのバインディングから実装を取り込む場合は ABI とライセンスを確認する。

## 開発ハーネスの改善

同じ指摘や手戻りが繰り返されたら、その場で直したエージェントの経験を次の担当にも引き継ぐ。判断や手順が必要なら該当する開発スキルに、入力から合否が一意に決まるなら既存の lint・ビルド・CI に反映する。機械検査はローカルでも同じコマンドで実行でき、違反したファイルと理由が分かるようにする。

個人スキルを利用できる環境では、検証内容に応じて次の手順を参照する。

- 再発した問題をテスト・lint・CI に落とし込む `$development-regression-harness`
- 実画面で複数レイヤーの途中フレームを照合する `$windows-gui-co-motion`
- PTY の出力完了を待って履歴やリサイズを検証する `$deterministic-pty-regression`
- 検証した exe・同梱ランタイムと配布 ZIP を照合する `$verify-tested-zip`

ファイルの肥大化に上限を設けるときは、対象ディレクトリの実測と責務を根拠にする。既に大きいファイルは拡大を防ぎ、関連する変更時に責務ごとに分ける。生成物や同梱ライブラリは自分たちが保守するコードと区別する。

## 履歴検索の変更

- セルの取得方法、幅の扱い、検索キャッシュを変更したら `cargo test --locked -p laztty-core search::regression` で一致本文と強調セルを確認する。全角・結合文字、非表示属性、折り返し、リサイズ、履歴破棄には固定の期待値がある。
- 性能は各版の release の `history_probe` を同じ入力で比較する。新規プロセスの初回と追記後は分けて報告する。[計測条件とコマンド](docs/vt-engines.md#再計測)

## ペイン内 WebView の検証

- APC の受理条件を変更したら、[Orzma v2 のワイヤーテスト](crates/terminal-core/src/orzma_v2/wire/tests.rs)と端末コアを確認する。PTY の読み取り境界は任意なので、終端の ESC とバックスラッシュの間も分割して試す。
- [Windows の APC スモーク](tools/check_orzma_apc_windows.py)でローカルと SSH 共有接続の描画・クリック・削除を検査する。同じ APC シーケンスで同じ配置が得られるかを確認し、ループバックと別 PC の結果は分けて記録する。重なり順・部分スクロールは実ウィンドウで確認し、実行ファイルと ConPTY の版、表示セルとクリック先の DOM 座標を記録する。[検証実績](docs/validation.md)

## ペイン内画像の検証

- DPI・ズーム変更では、行数と列数が同じままセルの物理寸法だけ変わるケースを含める。PTY のリサイズを省略できても Ghostty に新しいセル寸法を渡す必要がある。
- 背景合成を変えたら、単一ペインと分割ペインで、画像の外側の既定背景も画像表示前と比較する。半透明セルや WebView との重なりは RGB とアルファを分けて照合する。[KGP の実装と再検証](docs/kitty-graphics.md)

## 履歴スクロールの検証

- 同じ実行ファイルの実ウィンドウで、通常画面の履歴に 1 目盛りぶんの `WM_MOUSEWHEEL` を `+120` と `-120` の両方向に送る。履歴の端から離れた位置で、異なる位置の中間フレームを複数採取し、停止後の移動距離がセル高の 3 倍であることを物理 px で照合する。文字、セル背景、画像、WebView の座標は同じフレームから読む。[検証手順](docs/validation.md#ホイールの時間補間)
