# Windows 分離版の配布検証

この手順は GUI/CLI とサーバーを分離するための検証用です。通常の Windows CI、ZIP、Scoop の配布先は変更しません。生成する ZIP は **debug のテスト専用** です。リリースへの添付、実環境へのインストール、鍵や信頼設定の再利用はしないでください。

## PR での Scoop 更新・巻き戻し

配布手順などを変更した PR では [Split signing fixture](../../.github/workflows/split-signing-fixture.yml) が Windows で公開済みの単一 EXE 版 0.5.0 を隔離 Scoop にインストールし、使い捨て鍵で署名した 0.6.0 テスト ZIP に更新します。続いて `scoop reset laztty@0.5.0` で戻し、最後に分離版を新規インストールします。各段階でインストール先、シム、ショートカット、ZIP と展開後のファイル、公開 CLI を検査します。これは配布経路の確認であり、標準ユーザーでの GUI 起動・再接続や本番署名の検証ではありません。

## 手動の GitHub Actions で検証できる範囲

[ワークフローが既定ブランチに入ってから](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow)、`Split Windows ZIP fixture` を手動で実行できます。保存終了の制御経路と検証ツールに触れる PR でも実行します。Rust MSVC で 2 つの役割を別々にリンクし、ルートに `laztty.exe`、`laztty-server.exe`、固定版の ConPTY と OpenConsole、署名済みマニフェストを含む ZIP を世代ごとに 1 つ生成します。世代 A / B は同じソースから異なるイメージ版でリンクした別バイナリです。成果物を後から書き換えて別世代に見せることはしません。同一の使い捨て公開鍵を埋め込むので、相互に信頼できる実物の 2 世代になります。秘密鍵は Python プロセス内だけに置き、ファイル、環境変数、CI の Secrets のいずれにも置きません。

Scoop は隔離された固定版で、B の ZIP をインストールします。公開シム `laztty.exe` が動くこと、サーバー用シムが無いこと、署名を含めた展開後のファイルが ZIP と同一であることを確認します。報告の `native_rollout_checked: false` は、ここでは標準ユーザーによる独立起動と保存復元まで検証していないことを意味します。

## Windows デスクトップで実際の起動・復元を確認する

### 事前ビルド済み ZIP で検証する（VM 内にコンパイラ不要）

用意済みの隔離 Windows x64 VM に、管理者グループに所属しないローカルユーザーとして対話サインインし、通常の PowerShell を使います。既存の Laztty がない使い捨ての環境で、レビュー済みソース、`uv`、Python と依存パッケージ（Pillow・psutil）を用意します。Scoop、Rust MSVC、Zig、秘密鍵は検証する VM には不要です。

入力は **信頼した単一 EXE の旧 ZIP** と、**同じ一時公開鍵でビルドした、世代 ID の異なる署名済み debug ZIP A/B** の3本です。レビュー済みのビルドから未変更の ZIP と各 SHA-256 を受け取り、3本とも照合してから実行します。ZIP は既存のインストール先へ上書きしません。接続 smoke が出す JSON は ZIP の代替になりません。

```powershell
$legacy = 'C:/fixtures/legacy/laztty-windows-x64.zip'
$a = 'C:/fixtures/a/laztty-windows-x64.zip'
$b = 'C:/fixtures/b/laztty-windows-x64.zip'
$legacyHash = '<確認済みの旧 ZIP の SHA-256>'
$aHash = '<確認済みの ZIP A の SHA-256>'
$bHash = '<確認済みの ZIP B の SHA-256>'
uv run --script tools/check_session_generations_windows.py --previous-zip $legacy --previous-sha256 $legacyHash `
  --zip $a --sha256 $aHash
if ($LASTEXITCODE -ne 0) { throw 'Legacy-to-A acceptance failed' }
uv run --script tools/check_session_generations_windows.py --previous-zip $a --previous-sha256 $aHash `
  --zip $b --sha256 $bHash
if ($LASTEXITCODE -ne 0) { throw 'A-to-B acceptance failed' }
uv run --script tools/check_session_generations_windows.py --save-and-exit --result-json A-restores-A.json `
  --previous-zip $a --previous-sha256 $aHash --zip $b --sha256 $bHash
if ($LASTEXITCODE -ne 0) { throw 'Save-and-exit acceptance failed' }
```

旧→A、A→B はそれぞれ新しい一時プロファイルと private desktop で実行されます。検証スクリプトは非管理者・Medium integrity・Job Object 外であることと ZIP の SHA-256 を起動前に確かめます。どちらも公開の `laztty session` だけで起動・接続し、実際のプロセスとハッシュ、旧セッションの継続、ロールバック、強制停止後の復元、不要ランタイムの削除を確認します。両方が終了コード 0 で `ZIP upgrade, rollback, recovery and runtime cleanup passed` を返すまで合格にはしません。互換性の証跡には使ったソース・3 ZIP のハッシュ・2 ケースの成否を残し、テスト後は VM を破棄または復元します。

`--save-and-exit` は **B から A を保存終了し、A で復元する** 検査です。2 タブ・3 ペインの配置と作業ディレクトリ、B が終了しないことを確認します。成功しても、新版 B が旧ワークスペースを引き継いだ証拠ではありません。

**世代間転送を廃止する前の追加条件:** 同じ使い捨て標準ユーザー VM と上記の A/B を使い、別の一時プロファイルで次を実行します。転送が残っている版では失敗するのが正しい結果です。

```powershell
uv run --script tools/check_session_generations_windows.py --save-and-exit --recover-on-current --result-json B-restores-A.json `
  --previous-zip $a --previous-sha256 $aHash --zip $b --sha256 $bHash
if ($LASTEXITCODE -ne 0) { throw 'B did not restore the workspace from A' }
```

B 自身の GUI と、起動済み B サーバーによる元と同じワークスペースの所有を、PID・実行ファイル・保存先から確かめます。A への転送、同名の別ワークスペース、空のサーバーの停止だけでは合格になりません。最後の JSON の `cross_generation_restore_checked: true`、保存元／復元先の世代 ID、3 ペインの復元結果を、両 ZIP のハッシュとともに記録してください。この試験は既存の `save-and-exit` を直接使います。将来の `stop-previous` による旧世代の選別や、Scoop の更新・巻き戻しは別の検査です。

項目 4 の各実装 PR には、その head のフィクスチャで取得した両方の実機結果 JSON と commit SHA を添付します。合格は両方が `status: passed` で、B 復元側が `gui_is_invoked_client: true`、`cross_generation_restore_checked: true` を満たす場合だけです。`clean shutdown` は **A が正常保存した状態**であり、動作中の B が終了したという意味ではありません。強制停止を検査する別のシナリオにはこの条件を使いません。

転送を残した基準版でも B 復元を一度試し、その SHA と失敗 JSON を別名で保存します。`stage: preflight` の失敗だけでは実装の違いの証拠になりません。`list-saved-workspace` なら一覧の理由、`restore-gui` なら実際に起動した GUI の一致を確認し、どこまで進んだかを区別します。失敗時の `error` には例外の種類、検査コードのファイル名と行番号（該当する場合）、OS またはプロセスのエラー番号を残します。コマンド、端末の出力、絶対パスを含み得る例外メッセージは転載しません。結果ファイルは上書きしません。CI の緑や空サーバーの停止結果を、この VM の JSON の代わりには使いません。

### 隔離 VM 内で ZIP も作る場合

VM にビルド環境がすでにある場合だけ、[ビルド手順](../build.md) に従って次を使えます。旧 ZIP は信頼できる配布元から取得し、別に確認した SHA-256 を指定します。

```powershell
uv run --script tools/build_split_fixture_windows.py --out target/split-local `
  --legacy-zip C:/fixtures/legacy/laztty-windows-x64.zip `
  --legacy-sha256 <信頼した単一EXEリリース ZIP の SHA-256>
```

[GitHub の Windows ホストランナー](https://docs.github.com/en/actions/reference/runners/github-hosted-runners) は管理者で動作します。また [Windows Job Object](https://learn.microsoft.com/windows/win32/procthread/nested-jobs) によっては、通常のサーバー独立起動が許されません。実デスクトップの検証は管理者、または Job Object 内であれば開始前にエラーにします。別プロセスを手で立ち上げるなどの代替で合格にしません。未検証の環境で配布を切り替えません。

この手順の署名鍵とバイナリでは、本番の署名・ローテーション・実リリースを検証できません。本番配布を切り替える前には、正式な署名済み ZIP 自体で同じ検証を繰り返す必要があります。

## 追加の接続 smoke（GitHub の一時ジョブ内だけ）

フィクスチャ用 Windows ジョブで、ビルドする正確な commit と tree を固定し、次を実行します。

```powershell
uv run --script tools/build_split_fixture_windows.py --out target/split-managed `
  --check-scoop --check-managed-connect --expect-source <commit SHA> --expect-tree <tree SHA>
```

x64 の GitHub hosted・High integrity・Job Object 内でのみ、署名済み A の実 server と client を隔離 desktop で試します。server 不在の失敗と、server 起動後にローカル制御コマンドで実際のペインが 1 つ返ることを照合します。ログインや署名検査を迂回せず、待受だけの成功も合格扱いしません。セッションを閉じてから、署名済み B の CLI で A の空のサーバーに保存終了を依頼し、同じ PID が正常終了することも検査します。サーバーが停止した後の不在と、展開したコピーだけの署名を破損させた場合の拒否も確認します。公開用 ZIP・Scoop マニフェストは更新しません。

この証跡の `managed_connect` は昇格済み Job 内で既に起動したペアへの接続と、保存対象がない状態での世代をまたぐ停止です。正規の独立起動、非管理者での復元、ロールバック、正式署名は、上の別試験が引き続き必要です。`--legacy-zip` と同時には指定できません。
