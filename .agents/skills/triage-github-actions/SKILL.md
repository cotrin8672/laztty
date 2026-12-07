---
name: triage-github-actions
description: GitHub Actions の失敗、キャンセル、未実行を切り分け、PR の必須チェックと成果物を対象 SHA で確認する。CI の診断や進捗報告に使う。
---

# GitHub Actions の原因を切り分ける

1. PR の現在の head SHA とベース、対象 workflow のイベント、run ID、attempt を確認する。更新された PR では、古い run と現在の head の run を区別する。テストマージコミットが検査対象になる場合は、PR のチェック欄と実際に checkout された SHA も照合する。
2. run の結論とジョブ・ステップそれぞれの結論を見る。`failure` なら最初に失敗したステップのログを開き、終了コードより手前の診断を探す。ジョブが開始していない失敗は run や PR のアノテーションも読む。警告はレベルと発生箇所を確認し、失敗との関係をログで確かめる。
3. `cancelled` では同じ ref の新しい run と `concurrency` の設定を確認する。依存ジョブのキャンセルで集約チェックが失敗する場合は、その依存先までたどる。予定どおりの `skipped`（PR でのタグ公開など）はトリガー条件と照合する。
4. PR の必須チェックは `gh pr checks --required` と現在の head で確認する。チェック名や対象が曖昧ならブランチの ruleset と保護設定を読む。CI を組み替える場合は必須チェックの名前、全依存ジョブの実行結果、成果物名と公開条件を保つ。集約ジョブは `always()` で実行し、必要な依存ジョブがすべて成功した場合だけ通す。 [必須チェックの挙動](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/troubleshooting-required-status-checks)

## 読み取りコマンド

`$repo` は `owner/name`、`$workflow` はワークフローファイル名。PR の `headRefOid` を `$headSha` に、対象 run とジョブの `databaseId` を `$runId`、`$jobId` に入れる。再実行前の記録を調べるときは `gh run view` に `--attempt` で対象回を指定する。

```powershell
rtk proxy gh pr view $pr --repo $repo --json headRefOid,baseRefName,mergeStateStatus,statusCheckRollup
rtk proxy gh run list --repo $repo --commit $headSha --workflow $workflow --json databaseId,event,status,conclusion,url
rtk proxy gh run view $runId --repo $repo --json attempt,headSha,event,status,conclusion,jobs,url
rtk proxy gh run view $runId --repo $repo --job $jobId --log-failed
$checkId = rtk proxy gh api "repos/$repo/actions/jobs/$jobId" --jq '.check_run_url | split("/") | last'
rtk proxy gh api "repos/$repo/check-runs/$checkId/annotations" --paginate
rtk proxy gh pr checks $pr --repo $repo --required
```

進捗は「短い SHA、通過済みの段階、現在の段階または原因、run のリンク」を一文で伝える。完了まで依頼されている場合は段階が変わるたびに短く更新し、対象 run の必須チェックと依頼された成果物まで確認する。
