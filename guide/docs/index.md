# laztty ドキュメント

laztty は Windows 向けのターミナルです。[設定 API](config/index.md) では、Lua で起動シェル、フォント、配色、キー割り当てを変更する方法を説明します。

## 名前付きセッションと外部ツール

- 名前付きセッションのペインは、別のシェルから `laztty session panes work`、`laztty session split work --pane-id 0 --right`、`laztty session new-tab work -- nvim` で調べたり増やしたりできます。オプションと出力は [README の「GUI を閉じても端末を残す」](https://github.com/cotrin8672/laztty/blob/dev/README.md#gui-を閉じても端末を残す) を参照してください。
- Neovim の smart-splits.nvim v3 から laztty のペインへ移動・リサイズするアダプターがあります。設定は [Neovim 連携の手順](https://github.com/cotrin8672/laztty/blob/dev/integrations/neovim/README.md) を参照してください。
- ペインのプログラムが送る `OSC 1337;SetUserVar` で Lua からアクションを実行するには、[キーマップの `on_user_var_set`](config/keys.md#user-var-actions) を参照してください。
