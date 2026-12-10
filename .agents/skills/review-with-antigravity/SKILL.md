---
name: review-with-antigravity
description: Antigravity CLI（agy）で Gemini などの別モデルに差分の独立レビューを頼む。非対話モードの引数順、読み取り専用での実行、差分の渡し方、出力の検証を毎回同じ手順で行う。agy でのレビュー・調査依頼に使う。
---

# agy で独立レビューを頼む

## 実行する

1. `rtk proxy agy models` でモデル ID を確認する（例: `gemini-4-neon-medium`、`gemini-4-neon-high`、`gemini-4-hydrogen-high`）。表示名ではなく ID を `--model` に渡す。
2. レビュー対象のブランチの worktree で、差分とプロンプトをリポジトリ外の一時フォルダーに書き出す。プロンプトには差分ファイルの Windows パス（`cygpath -w` の出力）を書く。
3. `--mode plan` で実行し、一時フォルダーを `--add-dir` で読めるようにする。

```bash
dir=/tmp/agy-review && mkdir -p "$dir"
git diff origin/dev...HEAD > "$dir/change.diff"
# プロンプトに「$(cygpath -w "$dir/change.diff") を読んで。コマンドは実行しない」と書く
rtk proxy agy --model gemini-4-neon-medium --mode plan --print-timeout 20m \
  --add-dir "$(cygpath -w "$dir")" -p "$(cat "$dir/prompt.txt")" > "$dir/review.txt" 2>&1
```

- **`-p` は最後に置く。** `-p --model ...` の順だと `--model` がプロンプトとして読まれ、実行せずに終了する。
- **読み取り専用にするには `--mode plan` を使う。** plan なしの非対話モードでは agy が worktree にファイルを書ける（確認済み）。plan ではリポジトリと `--add-dir` のファイルを読める。
- **plan ではコマンドを実行できない。** `--settings '{"permissions":{"allow":["command(git diff)"]}}'` を渡しても拒否され、`no output produced — a tool required the "command" permission` で終わる。差分は agy に `git diff` させず、ファイルで渡す。
- 差分をプロンプトに直接埋め込まない。Windows のコマンドラインは約 32K 文字で切れる。
- プロンプト中のパスを sed で組み立てると `\` が落ちて壊れる。`printf '%s'` で書く。

コマンドを実行させたい調査（読み取り専用でなくてよい場合）では、plan を外して `--settings '{"permissions":{"allow":["command(git diff)"]}}'` で許可する。ルールは `command(<前方一致の接頭辞>)` で書き、`*` を付けない（`command(git diff)` は `git diff origin/dev...HEAD` も許可する）。`command(*)` のような広いワイルドカードは使わない。

## プロンプトに書くこと

- 変更の目的と、特に見てほしい観点（正しさ・状態遷移・エラー時の動作・テストの不足・ドキュメントとの食い違い・不要なコード）。ファイルを編集しないこと。
- 出力形式: 指摘ごとに重大度（must-fix / should-fix / nit）、ファイルと行、内容、修正案。最後に `判定: OK` か `判定: 要修正` の 1 行。
- **指摘がなくても、確認した観点とその根拠を書かせる。** 「問題がなければ LGTM とだけ書く」と指示すると、読んだ範囲が分からない返答になる。
- 再レビューでは前回の指摘への対応を列挙する。見送った指摘は理由を添えて渡し、「再指摘不要」とは書かない。理由が不十分なら再指摘させる。

## 結果を確かめる

- 指摘はそのまま採用せず、該当コードを読んで妥当か判断する。採否と理由をユーザーへの報告に残す。
- 返答が短すぎるときは、実際に読んだファイルを会話ログで確かめる。`rtk proxy agy conversations list` で会話 ID を探し、`~/.gemini/antigravity-cli/brain/<会話 ID>/.system_generated/logs/transcript.jsonl` の `read_file` の呼び出しを見る。
