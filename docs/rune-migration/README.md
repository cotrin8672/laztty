# Rune 全面移行 — Windows クライアントの Stacked PR 計画

**決定案**：描画・提示を最新 Rune の `rune-gpu` DX12 と新しいテキスト API に統一し、`wgpu`・`naga`・`wgpu-hal` を外す。ウィンドウ・入力も `rune-window` へ統一し、`winit` を依存グラフから外す。`<leader>` 待ちの IME 前段制御は `WH_GETMESSAGE` フックで行う。現行の WebView2 と laztty 所有の DirectComposition ツリーは維持する。CEF、他 OS、セッションプロトコル、Ghostty、UI 全体の Rune アプリ化は対象外。

- 起点：[laztty origin/dev `8a2ba0fc`](https://github.com/cotrin8672/laztty/commit/8a2ba0fc7fe22c9b2d1c737f681ecfb136e10163)。`codex/rune-migration` は計画用。v0.6 のリリース作業ツリー・タグ・`main` は変更しない。
- 現行：`cargo metadata --locked --offline`（Windows MSVC）で Rune `ae4d6ab25fc0e73576005435a2f52af0942fe314`、wgpu 30.0.1、Rune 版 winit 0.30.13 を確認。[#268](https://github.com/cotrin8672/laztty/pull/268) は closed、未統合。`e6d004d` への更新も Renovate の承認設定も前提にしない。
- 目標：[Rune dev `8cde66d57930264490b291a00c7b5e5819ae954d`](https://github.com/anomalyco/rune/tree/8cde66d57930264490b291a00c7b5e5819ae954d)。Rust 1.100.1 で解決する（Rune の manifest は `default-features = false` の workspace 継承に 1.99 以降が必要）。浮動ブランチを使わない。着手時に先端との差分を調べ、上流修正で更新するなら全 Rune 依存の SHA と[互換性調査](compatibility.md)を一緒に更新し、該当検証を再実行する。

## 依存順：PR 1 描画 → PR 2 ウィンドウ

実装は **2 本の直列スタック**。PR 1 は `dev` 宛て、PR 2 は編集中は PR 1 ブランチ宛て（`codex/rune-render-dx12`）の Draft とし、PR 1 がマージされたら `dev` 宛てに付け替えて差分と必須 `check` を再確認する。計画時点では製品の依存を変更しない。実装 PR 1 に計画文書と更新を含める。

| 段階 | 実装前の必須条件 | 変更範囲と終了条件 |
|---|---|---|
| PR 1 `codex/rune-render-dx12` | 旧版の[基準計測](validation.md)。製品外の一時 Cargo プロジェクトで [G1–G3](compatibility.md) を検証 | 最新 Rune に統一、wgpu 系を除去。ホストの実装は維持。グリッド・WebView2・WARP・入力が通常起動で合格すること。 |
| PR 2 `codex/rune-window` | PR 1 の先端に積む。W1 は `WH_GETMESSAGE` フックと単体試験、W2–W3 は既存の Win32 サブクラス・HWND 経路で検証する | `client` のイベントループ・入力・ウィンドウを置換。`winit` が依存グラフから消え、サーバー分離と配布 ZIP を含む全検査に合格すること。 |

### 作業ツリーとレビュー

リリース用 checkout で pull/switch せず、各開始時に `git status -sb` と `git fetch origin`、`git rev-parse origin/dev` で先端を確認する。次の作成コマンドは元のリポジトリ直下で、それぞれの開始時にだけ実行する。

```powershell
# PR 1（origin/dev の先端から）
git worktree add --no-track -b codex/rune-render-dx12 ../laztty-rune-render origin/dev
# PR 2（PR 1 ブランチの先端から積む）
git worktree add --no-track -b codex/rune-window ../laztty-rune-window codex/rune-render-dx12
```

両実装シェルで同じ絶対パスの `$env:CARGO_TARGET_DIR` と `$env:RUSTC_WRAPPER = 'sccache'` を指定する。リリース用 target とは分離し、成果物はビルド直後に SHA とともに保存する。worktree は残してパスを報告する。各ゲートで不足が判明したら、最小再現・不足 API・判断案を報告して実装を停止する。実装後は PR 1 を `gh pr create --draft --base dev --head codex/rune-render-dx12`、PR 2 を `gh pr create --draft --base codex/rune-render-dx12 --head codex/rune-window` で作り、PR 1 のマージ後に PR 2 を `gh pr edit --base dev` で付け替える。auto-merge は使わず、最新 dev 取り込み後の必須 `check` と人のレビューを経てマージコミットで統合する。

### PR 1 の実施内容

1. 比較基準と不足試験。`tools/check_split_windows.py` と `.github/workflows/windows.yml` のサーバー禁止依存に Rune 系クレートを追加。旧名も検出し、判定差分は人が確認する。
2. 依存解決。ルート `Cargo.toml` から Rune 由来の `wgpu-hal`・`naga`・`parley_engine` パッチを削除し、`portable-pty` と一時的に `winit` フォークパッチ（`0.30.13`）を維持する。PR 1 は描画境界だけを切り替え、PR 2 で `winit` を削除する。
3. `crates/terminal-render/Cargo.toml` の Rune 系を同一 SHA に固定し、`wgpu` と `pollster` を削除。`rune` の feature は `embedded-fonts`・`png`・`terminal-grid`・`wgsl-compiler`・`uber-shaders` を明示する（`uber-shaders` がないと画像・色グリフの描画がスキップされる）。旧 profile を整理し、`rune-text`・`rune-text-fonts`・`rune-text-raster`・`rune-render-core`・`rune-font`・`rune-gpu` の `opt-level = 2` を設定する。
4. テキスト → グリッド・画像・カスタムパス → 提示と復旧 → 監査の順で移植。`Renderer` とフレームの型が不可分なので同一 PR 先端で一括検証する。`rune-gpu` の DX12 デバイスに統一し、wgpu とのクロスデバイス同居はしない。DirectComposition は Rune の `d3d11_interop` の共有テクスチャと共有フェンスで D3D12 レンダーと D3D11 コピーを接続する。
5. `Cargo.lock`、`.github/renovate.json`、`docs/quality.md`、`docs/rendering.md` を同期。Rune 本体と `rune-gpu` を同じ更新グループにまとめて承認制にし、`winit` の独立更新を止める（PR 2 で `winit` ごと削除）。

### PR 2 の実施内容

1. `crates/laztty/Cargo.toml` の `client` だけで `rune-window`（Windows）を有効化し、イベントループ・Wake・HWND・テストホストをまとめて置換する。ルートの `winit` パッチを削除する。
2. `<leader>` 待ちの変換前処理は `WH_GETMESSAGE` フックで再現し、`PM_REMOVE` で取り出した対象キーだけを `TranslateMessage` 前にディスパッチして `WM_NULL` に置き換える。非破壊の `PM_NOREMOVE` 先読みではディスパッチも書き換えもしない。スキップ印はスキャンコード付きキューで保持し、合成でない物理キー押下の `KeyboardInput` が同じスキャンコードの印だけを消費する。単体試験で非 leader の `WM_CHAR` 生成、leader の非生成、`PM_NOREMOVE` の非ディスパッチ、ディスパッチ中の印を確認する。UI クロームは挙動維持を優先し、`El` 化は別提案にする。
3. `winit` をロック・Renovate・分割ビルド検査・文書から除去する。全 Windows E2E、分割ビルド、配布 ZIP を確認する。

**戻し方**：未統合なら該当 PR と後続を止める。統合後の入力回帰は PR 2、描画回帰は PR 1 まで依存の逆順に revert PR を作る。manifest・lock・更新規則・試験を同じ版に揃える。公開版の修正は混ぜない。
