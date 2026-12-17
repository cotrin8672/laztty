# Windows 分離版の配布検証（明示実行のみ）

この手順は GUI/CLI とサーバーを分離するための検証用です。通常の Windows CI、ZIP、Scoop の配布先は変更しません。生成する ZIP は **debug のテスト専用** です。リリースへの添付、実環境へのインストール、鍵や信頼設定の再利用はしないでください。

## GitHub Actions で検証できる範囲

[ワークフローが既定ブランチに入ってから](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow)、`Split Windows ZIP fixture` を手動で実行します。Rust MSVC で 2 つの役割を別々にリンクし、ルートに `laztty.exe`、`laztty-server.exe`、固定版の ConPTY と OpenConsole、署名済みマニフェストを含む ZIP を世代ごとに 1 つ生成します。世代 A / B は同じソースから異なるイメージ版でリンクした別バイナリです。成果物を後から書き換えて別世代に見せることはしません。同一の使い捨て公開鍵を埋め込むので、相互に信頼できる実物の 2 世代になります。秘密鍵は Python プロセス内だけに置き、ファイル、環境変数、CI の Secrets のいずれにも置きません。

Scoop は隔離された固定版で、B の ZIP をインストールします。公開シム `laztty.exe` が動くこと、サーバー用シムが無いこと、署名を含めた展開後のファイルが ZIP と同一であることを確認します。報告の `native_rollout_checked: false` は、ここでは GUI の接続・復元まで検証していないことを意味します。

## Windows デスクトップで実際の起動・復元を確認する

用意済みの隔離 Windows x64 VM に、非管理者としてサインインし、通常の PowerShell から実行します。別途有料の CI インスタンスやクラウド契約は必須ではありません。ディスプレイセッションと Rust MSVC・Zig は [ビルド手順](../build.md) を参照してください。Windows の既存ユーザー環境や Scoop の本番環境では実行せず、テスト後に VM を破棄または元に戻してください。

```powershell
uv run --script tools/build_split_fixture_windows.py --out target/split-local `
  --legacy-zip C:/fixtures/laztty-windows-x64.zip `
  --legacy-sha256 <信頼した単一EXEリリースZIPのsha256>
```

実行するのは公開の `laztty session` コマンドです。旧 ZIP → A、A → B をそれぞれ展開し、そのまま使って、旧セッションの継続、ロールバック、強制停止後の復元、不要になったランタイムの削除を検証します。旧 ZIP は信頼できる配布元から取得し、別に確認したハッシュを指定します。必要なら検証用 ZIP を変更せず `tools/check_session_generations_windows.py --previous-zip … --zip …` で再実行できます。

[GitHub の Windows ホストランナー](https://docs.github.com/en/actions/reference/runners/github-hosted-runners) は管理者で動作します。また [Windows Job Object](https://learn.microsoft.com/windows/win32/procthread/nested-jobs) によっては、通常のサーバー独立起動が許されません。実デスクトップの検証は管理者、または Job Object 内であれば開始前にエラーにします。別プロセスを手で立ち上げるなどの代替で合格にしません。自動化する場合も、信頼したコミットのみを起動する隔離 VM を使い、非管理者の対話セッションと通常のサーバー起動が可能かを先に検査します。未検証の環境で配布を切り替えません。

この手順の署名鍵とバイナリでは、本番の署名・ローテーション・実リリースを検証できません。本番配布を切り替える前には、正式な署名済み ZIP 自体で同じ検証を繰り返す必要があります。

## 追加の接続 smoke（GitHub の一時ジョブ内だけ）

明示承認した検証用 draft の Windows ジョブで、ビルドする正確な commit と tree を固定し、次を実行できます。既定の workflow はこのモードを実行しません。

```powershell
uv run --script tools/build_split_fixture_windows.py --out target/split-managed `
  --check-scoop --check-managed-connect --expect-source <commit SHA> --expect-tree <tree SHA>
```

x64 の GitHub hosted・High integrity・Job Object 内でのみ、署名済み B の実 server と client を隔離 desktop で試します。server 不在の失敗と、server 起動後にローカル制御コマンドで実際のペインが 1 つ返ることを照合します。ログインや署名検査を迂回せず、待受だけの成功も合格扱いしません。server を停止した後の不在と、展開したコピーだけの署名を破損させた場合の拒否も確認します。公開用 ZIP・Scoop マニフェストは更新しません。

この証跡の `managed_connect` は昇格済み Job 内で既に起動したペアへの接続のみです。正規の独立起動、非管理者での復元、ロールバック、正式署名は、上の別試験が引き続き必要です。`--legacy-zip` と同時には指定できません。
