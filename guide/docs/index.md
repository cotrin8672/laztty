# laztty ドキュメント

Windows ターミナル laztty のガイドです。まずは設定を一つ試すか、端末の中で開きたいコンテンツに合った方式を選んでください。

<div class="grid cards" markdown>

-   **はじめての設定**

    ---

    最小の `laztty.lua`、探索順、省略時の既定値、ウィンドウとセッションへの反映時期を確認します。

    [はじめての設定へ](config/index.md)

-   **フォント・背景・カーソル**

    ---

    フォント、Desktop Acrylic、不透明度、カーソル形状、配色、サイドバーとタイトルバーの設定例をまとめています。

    [外観ガイドへ](config/appearance.md)

-   **キーマップとイベント**

    ---

    `keymap.set`・`keymap.del`、Leader キー、キーテーブル、キーへの関数の割り当て、SSH 起動、`on_user_var_set`、`on_command_finished` の書き方を説明します。

    [キーマップガイドへ](config/keys.md)

-   **設定項目・アクション一覧**

    ---

    設定名から既定値と許容範囲を、操作名からキーに割り当てられるアクションを引けます。

    [設定項目リファレンス](config/reference.md) · [アクション一覧](config/actions.md)

-   **端末に WebView を表示する**

    ---

    [Orzma v2 で端末出力に HTML や SVG を置く](protocol/orzma-v2.md)。

-   **テスト結果を読む**

    ---

    [品質レポート](https://cotrin8672.github.io/laztty/quality/)で計測元のコミットを確認し、[各検査が何を確かめるか](quality-methods.md)を調べられます。

</div>

## ウィンドウを閉じた後に戻る

`laztty`、`laztty -- nvim`、ランチャーから開いた新しいウィンドウには、それぞれ独立したセッションができます。サーバーは必要に応じて自動で起動し、空いている名前を付けます。PowerShell では `$env:LAZTTY_SESSION` で現在の名前を確認できます。自分で名前を付けるには `laztty session new work` を使います。

ウィンドウを閉じても、中のシェルやアプリは動き続けます。別のシェルで `laztty session list` を実行して名前を調べ、以下の `work` をその名前に置き換えてください。

| 目的 | コマンド |
| --- | --- |
| 実行中の端末に戻る、または別のウィンドウから接続する | `laztty session attach work` |
| セッション内のプログラムをすべて終了し、保存した配置も削除する | `laztty session close work` |
| Windows 再起動やサーバー停止後に、復旧できる配置を調べる | `laztty session recover --list` |
| 保存されたタブ・分割・作業フォルダーで新しいシェルを開く | `laztty session recover work` |

最後のペインを閉じるか、すべての子プロセスが自然終了するとセッションも終了します。通常の起動で以前のセッションが自動的に開くことはありません。

復旧の対象は通常権限で作成したローカルセッションです。画面履歴や未保存の編集内容は復元できません。対応アプリの再開を有効にする方法は [`program_resume`](config/reference.md#program-resume) を参照してください。保存した配置を復旧せずに削除する場合だけ `laztty session recover work --discard` を実行します。

自動で名前が付いたセッションの復旧候補は、保存日時が新しい10件を残します。11件目以降は、サーバーが停止を初めて確認してから30日以上たつと整理します。長く残したい作業には `laztty session new work` のように自分で名前を付けてください。自分で付けた名前の保存は自動整理の対象外です。

## 名前付きセッションと外部ツール

- 名前付きセッションのペインは、別のシェルから `laztty session panes work`、`laztty session split work --pane-id 0 --right`、`laztty session new-tab work -- nvim` で調べたり増やしたりできます。オプションと出力は [README の「GUI を閉じても端末を残す」](https://github.com/cotrin8672/laztty/blob/dev/README.md#gui-を閉じても端末を残す) を参照してください。
- Neovim の smart-splits.nvim v3 から laztty のペインへ移動・リサイズするアダプターがあります。設定は [Neovim 連携の手順](https://github.com/cotrin8672/laztty/blob/dev/integrations/neovim/README.md) を参照してください。同じ Ctrl+h / j / k / l を Neovim の中と外で使い分けるには、[キーに関数を割り当てる](config/keys.md#key-functions) を参照してください。
- ペインのプログラムが送る `OSC 1337;SetUserVar` で Lua からアクションを実行するには、[キーマップの `on_user_var_set`](config/keys.md#user-var-actions) と [イベント API の契約](config/actions.md#events) を参照してください。
- `OSC 9;本文` または `OSC 777;notify;見出し;本文` は Windows のデスクトップ通知になります。非アクティブなペインからでも通知し、同じセッションの GUI が複数あれば 1 つだけに届けます。GUI がない間の通知は保存しません。OS の通知設定が優先されます。`OSC 9;4` は従来どおりタスク進捗で、通知は出しません。
- エディターで設定名やアクションを補完するには、[エディター補完（LuaLS）](config/editor.md) を参照してください。
- 最新のカバレッジ、複雑度、ミューテーションテスト、CI チェックの結果は [品質レポート](https://cotrin8672.github.io/laztty/quality/) で確認できます。
