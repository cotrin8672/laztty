# laztty ドキュメント

laztty は Windows 向けのネイティブターミナルです。起動シェル、フォント、配色、キーマップ、シェルイベントを `laztty.lua` で設定できます。

<div class="grid cards" markdown>

-   **はじめての設定**

    ---

    最小の `laztty.lua`、探索順、組み込みプロファイルとの違い、通常 GUI と名前付きセッションの反映時期を確認します。

    [はじめての設定へ](config/index.md)

-   **フォント・背景・カーソル**

    ---

    フォント、Desktop Acrylic、不透明度、カーソル形状、配色、サイドバーとタイトルバーの設定例をまとめています。

    [外観ガイドへ](config/appearance.md)

-   **キーマップとイベント**

    ---

    `config.keys`、`keymap.set`、Leader キー、キーテーブル、キーへの関数の割り当て、SSH 起動、`on_user_var_set`、`on_command_finished` の書き方を説明します。

    [キーマップガイドへ](config/keys.md)

-   **設定項目・アクション一覧**

    ---

    最上位 26 項目・色 12 項目の全リファレンスと、全 39 アクション（名前付きセッション対応を含む）を用途別に引けます。

    [設定項目リファレンス](config/reference.md) · [アクション一覧](config/actions.md)

</div>

## 名前付きセッションと外部ツール

- 名前付きセッションのペインは、別のシェルから `laztty session panes work`、`laztty session split work --pane-id 0 --right`、`laztty session new-tab work -- nvim` で調べたり増やしたりできます。オプションと出力は [README の「GUI を閉じても端末を残す」](https://github.com/cotrin8672/laztty/blob/dev/README.md#gui-を閉じても端末を残す) を参照してください。
- Neovim の smart-splits.nvim v3 から laztty のペインへ移動・リサイズするアダプターがあります。設定は [Neovim 連携の手順](https://github.com/cotrin8672/laztty/blob/dev/integrations/neovim/README.md) を参照してください。同じ Ctrl+h / j / k / l を Neovim の中と外で使い分けるには、[キーに関数を割り当てる](config/keys.md#key-functions) を参照してください。
- ペインのプログラムが送る `OSC 1337;SetUserVar` で Lua からアクションを実行するには、[キーマップの `on_user_var_set`](config/keys.md#user-var-actions) と [イベント API の契約](config/actions.md#events) を参照してください。
- エディターで設定名やアクションを補完するには、[エディター補完（LuaLS）](config/editor.md) を参照してください。
- 最新のカバレッジ、複雑度、ミューテーションテスト、CI チェックの結果は [品質レポート](https://cotrin8672.github.io/laztty/quality/) で確認できます。
