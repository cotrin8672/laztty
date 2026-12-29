# Rune 全面移行 — Windows クライアントの Stacked PR 計画

**決定案**：描画・提示を最新 Rune の `rune-gpu` DX12 と新しいテキスト API に統一し、`wgpu`・`naga`・`wgpu-hal` を外す。ウィンドウ・入力は `winit` を維持し、`rune-window` への移行は IME の前段フックなど不足 API が解消するまで保留する。現行の WebView2 と laztty 所有の DirectComposition ツリーは維持する。CEF、他 OS、セッションプロトコル、Ghostty、UI 全体の Rune アプリ化は対象外。

- 起点：[laztty origin/dev `8a2ba0fc`](https://github.com/cotrin8672/laztty/commit/8a2ba0fc7fe22c9b2d1c737f681ecfb136e10163)。`codex/rune-migration` は計画用。v0.6 のリリース作業ツリー・タグ・`main` は変更しない。
- 現行：`cargo metadata --locked --offline`（Windows MSVC）で Rune `ae4d6ab25fc0e73576005435a2f52af0942fe314`、wgpu 30.0.1、Rune 版 winit 0.30.13 を確認。[#268](https://github.com/cotrin8672/laztty/pull/268) は closed、未統合。`e6d004d` への更新も Renovate の承認設定も前提にしない。
- 目標：[Rune dev `8cde66d57930264490b291a00c7b5e5819ae954d`](https://github.com/anomalyco/rune/tree/8cde66d57930264490b291a00c7b5e5819ae954d)。Rust 1.100.1 で解決する（Rune の manifest は `default-features = false` の workspace 継承に 1.99 以降が必要）。浮動ブランチを使わない。着手時に先端との差分を調べ、上流修正で更新するなら全 Rune 依存の SHA と[互換性調査](compatibility.md)を一緒に更新し、該当検証を再実行する。

## 依存順：PR 1 描画 → PR 2 ウィンドウ（保留）

実装は **2 本の直列スタック**。両方とも `dev` 宛てとし、親ブランチ宛ての PR は作らない。PR 2 は PR 1 のマージ後に分岐する。計画時点では製品の依存を変更しない。実装 PR 1 に計画文書と更新を含める。

| 段階 | 実装前の必須条件 | 変更範囲と終了条件 |
|---|---|---|
| PR 1 `codex/rune-render-dx12` | 旧版の[基準計測](validation.md)。製品外の一時 Cargo プロジェクトで [G1–G3](compatibility.md) と正規版 winit の互換性を検証 | 最新 Rune に統一、wgpu 系を除去。ホストの実装は維持。グリッド・WebView2・WARP・入力が通常起動で合格すること。 |
| PR 2 `codex/rune-window`（保留） | PR 1 マージ済み。W1–W3 とクリップボードの適合性を確認。W1 の変換前メッセージフックは調査時点で Rune に公開 API がない | `client` のイベントループ・入力・ウィンドウを置換。winit が依存グラフから消え、サーバー分離と配布 ZIP を含む全検査に合格すること。W1 が解消しない限り着手・PR 作成をしない。 |

### 作業ツリーとレビュー

リリース用 checkout で pull/switch せず、各開始時に `git status -sb` と `git fetch origin`、`git rev-parse origin/dev` で先端を確認する。次の作成コマンドは元のリポジトリ直下で、それぞれの開始時にだけ実行する。

```powershell
# PR 1
git worktree add --no-track -b codex/rune-render-dx12 ../laztty-rune-render origin/dev
# PR 2（PR 1 統合後に再 fetch してから）
git worktree add --no-track -b codex/rune-window ../laztty-rune-window origin/dev
```

両実装シェルで同じ絶対パスの `$env:CARGO_TARGET_DIR` と `$env:RUSTC_WRAPPER = 'sccache'` を指定する。リリース用 target とは分離し、成果物はビルド直後に SHA とともに保存する。worktree は残してパスを報告する。各ゲートで不足が判明したら、最小再現・不足 API・判断案を報告して実装を停止する。実装後は `gh pr create --draft --base dev --head <branch>`。auto-merge は使わず、最新 dev 取り込み後の必須 `check` と人のレビューを経てマージコミットで統合する。

### PR 1 の実施内容

1. 比較基準と不足試験。`tools/check_split_windows.py` と `.github/workflows/windows.yml` のサーバー禁止依存に Rune 系クレートを追加。旧名も検出し、判定差分は人が確認する。
2. 依存解決。ルート `Cargo.toml` から Rune 由来の `wgpu-hal`・`naga`・`parley_engine` パッチを削除し、`portable-pty` とウィンドウ用 `winit` フォークパッチ（`0.30.13`）は維持する。`winit` は PR 2 の window 移行まで固定したままにする。
3. `crates/terminal-render/Cargo.toml` の Rune 系を同一 SHA に固定し、`wgpu` と `pollster` を削除。`rune` の feature は `embedded-fonts`・`png`・`terminal-grid`・`wgsl-compiler`・`uber-shaders` を明示する（`uber-shaders` がないと画像・色グリフの描画がスキップされる）。旧 profile を整理し、`rune-text`・`rune-text-fonts`・`rune-text-raster`・`rune-render-core`・`rune-font`・`rune-gpu` の `opt-level = 2` を設定する。
4. テキスト → グリッド・画像・カスタムパス → 提示と復旧 → 監査の順で移植。`Renderer` とフレームの型が不可分なので同一 PR 先端で一括検証する。`rune-gpu` の DX12 デバイスに統一し、wgpu とのクロスデバイス同居はしない。DirectComposition は Rune の `d3d11_interop` の共有テクスチャと共有フェンスで D3D12 レンダーと D3D11 コピーを接続する。
5. `Cargo.lock`、`.github/renovate.json`、`docs/quality.md`、`docs/rendering.md` を同期。Rune 本体と `rune-gpu` を同じ更新グループにまとめて承認制にし、`winit` の独立更新は止める。

### PR 2 の保留条件

1. W1（leader 待ちに IME へキーを渡さない処理）は、変換前フックの代わりに leader 中だけ IME を外す回避策を試作中（[互換性調査](compatibility.md#w1--メッセージ変換前の-ime-制御)）。日本語 IME の実機確認で通るまで PR 2 は作成しない。通らなければ上流のフックまたは同等の公開 API を合意・検証する。
2. 再開時は `crates/laztty/Cargo.toml` の `client` だけで `rune-window`（Windows）を有効化し、イベントループ・Wake・HWND・テストホストをまとめて置換。PR 1 と異なる Rune SHA が必要なら先に G1–G3 を再実施する。`rune-transfer` は HWND・Unicode・競合・空文字クリアの既存試験条件を満たす場合に採用する。UI クロームの `El` 化は別提案にする。

**戻し方**：未統合なら該当 PR と後続を止める。統合後の入力回帰は PR 2、描画回帰は PR 1 まで依存の逆順に revert PR を作る。manifest・lock・更新規則・試験を同じ版に揃える。公開版の修正は混ぜない。
