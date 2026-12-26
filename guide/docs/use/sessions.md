# セッションに戻る・復旧する

`laztty`、`laztty -- nvim`、ランチャーから開いた新しいウィンドウには、それぞれ独立したセッションができます。サーバーは必要に応じて自動で起動し、空いている名前を付けます。PowerShell では `$env:LAZTTY_SESSION` で現在の名前を確認できます。自分で名前を付けるには `laztty session new work` を使います。

ウィンドウを閉じても、中のシェルやアプリは動き続けます。別のシェルで `laztty session list` を実行して名前を調べ、以下の `work` をその名前に置き換えてください。

| 目的 | コマンド |
| --- | --- |
| 実行中の端末に戻る、または別のウィンドウから接続する | `laztty session attach work` |
| セッション内のプログラムをすべて終了し、保存した配置も削除する | `laztty session close work` |
| Windows 再起動やサーバー停止後に、復旧できる配置を調べる | `laztty session recover --list` |
| 保存されたタブ・分割・作業フォルダーで新しいシェルを開く | `laztty session recover work` |

最後のペインを閉じるか、すべての子プロセスが自然終了するとセッションも終了します。通常の起動で以前のセッションが自動的に開くことはありません。

復旧の対象は通常権限で作成したローカルセッションです。画面履歴や未保存の編集内容は復元できません。対応アプリの再開を有効にする方法は[アプリも再開する](#resume)を参照してください。保存した配置を復旧せずに削除する場合だけ `laztty session recover work --discard` を実行します。

自動で名前が付いたセッションの復旧候補は、保存日時が新しい10件を残します。11件目以降は、サーバーが停止を初めて確認してから30日以上たつと整理します。長く残したい作業には `laztty session new work` のように自分で名前を付けてください。自分で付けた名前の保存は自動整理の対象外です。

## アプリも再開する { #resume }

`shell.resume` を `"ask"` にすると、復旧するときにアプリを起動し直すか確認できます。既定は `"off"` で、復旧すると通常のシェルが開きます。

```ts
import { config } from "laztty";

config({ shell: { resume: "ask" } });
```

!!! warning "再開用の引数がディスクに保存されます"
    `"ask"`・`"auto"`・関数にすると、アプリが報告した引数と作業フォルダーがディスクに保存されます。引数にパスワードや API キーを含むアプリを使う場合は、`"off"` のままにしてください。

再開できるのは、OSC 7577 で再開候補を送るアプリだけです。確認なしで再開する条件や関数の書き方は、[設定の基本（アプリの再開候補を保存する）](../customize/config.md#resume)と[型定義の `ResumeDecision`](../types/laztty.d.ts)にあります。

## 名前付きセッションと外部ツール

- 名前付きセッションのペインは、別のシェルから `laztty session panes work`、`laztty session split work --pane-id 0 --right`、`laztty session new-tab work -- nvim` で調べたり増やしたりできます。オプションと出力は [README の「GUI を閉じても端末を残す」](https://github.com/cotrin8672/laztty/blob/dev/README.md#gui-を閉じても端末を残す) を参照してください。
- Neovim の smart-splits.nvim v3 から laztty のペインへ移動・リサイズするアダプターがあります。設定は [Neovim 連携の手順](https://github.com/cotrin8672/laztty/blob/dev/integrations/neovim/README.md) を参照してください。同じ Ctrl+h / j / k / l を Neovim の中と外で使い分けるには、[キーに関数を割り当てる](../customize/keymap.md#key-functions) を参照してください。
- ペインのプログラムが送る `OSC 1337;SetUserVar` でアクションを実行するには、[`on("userVarChanged", ...)`](../reference/api.md#events) を参照してください。
- 最新のカバレッジ、複雑度、ミューテーションテスト、CI チェックの結果は [品質レポート](https://cotrin8672.github.io/laztty/quality/) で確認できます。


## Control an explicit GUI window

Window-local shortcuts also have a typed CLI entry point. Start an ordinary local
session and list its actual attached windows:

```sh
laztty session view list work
```

The JSON response contains the session's current `session_id`, and each window's
`view_id` and currently selected `pane_id`. Use those IDs rather than guessing
which window is focused:

```sh
laztty session view run work --session-id SESSION_ID --view-id VIEW_ID increase-font-size
laztty session view run work --session-id SESSION_ID --view-id VIEW_ID --pane-id PANE_ID scroll-by-line -3
laztty session view run work --session-id SESSION_ID --view-id VIEW_ID toggle-maximize-window
laztty session view run work --help
```

The last command lists all accepted GUI actions. Search, copy mode, scroll, copy/paste,
interrupt, and releasing WebView focus require the named pane to still be active in
the view. Clipboard and interrupt actions additionally need that native window to be
foreground. Key-table activation can name an existing configured table, not
evaluate arbitrary functions or synthesize keystrokes. Its `--sticky` flag makes it
non-one-shot. For window-only operations, omit `--pane-id`.

This command requires a local logon owner and a live native window; it does not
operate through SSH or start a window. GUI actions run the same implementation as
the corresponding shortcut/configuration action; for example, a font or sidebar
change may resize the shared session according to the existing geometry rules.
A replaced session, unknown view, inactive pane or unauthorized action is an error;
the CLI never chooses a different view on your behalf. `{"result":"invoked"}` means
the window invoked its handler. Some handlers send normal asynchronous session
commands, so this is not a promise that every resulting paint or PTY operation has
completed. If the window does not acknowledge within eight seconds, the command
reports an unknown outcome and does not retry automatically.
