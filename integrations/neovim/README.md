# Neovim の smart-splits.nvim 連携

Neovim 0.11 以降と smart-splits.nvim v3 を使います。リポジトリの `integrations/neovim` を `runtimepath` に追加し、次の設定を `init.lua` に入れます。[smart-splits.nvim v3 のインストールとキー設定](https://github.com/smart-splits-nvim/smart-splits.nvim/tree/v3.0.0#installation)

```lua
vim.opt.runtimepath:prepend([[C:/src/laztty/integrations/neovim]])
require('smart-splits').setup({
  mux = { backend = 'laztty.smart_splits' },
})
```

`C:/src/laztty` は laztty のチェックアウト先に置き換えます。`laztty session new work -- nvim` で名前付きセッションを作るか、既存の名前付きセッションのペインで Neovim を起動します。laztty が実行ファイルのパス、セッション名、セッションの世代、ペイン ID を環境変数で渡します。

smart-splits は Neovim 内のウィンドウ間を移動します。Neovim のウィンドウ配置の端では、同じタブ内で、その方向にある laztty ペインへフォーカスを移します。移動先のペインがない場合は、smart-splits の `move.at_edge` が折り返しや分割などを処理します。リサイズでは、Neovim のウィンドウが対象の軸いっぱいに広がっているときに、現在の laztty ペインのサイズを変えます。キーが laztty 側で処理される場合は、Neovim に届くよう割り当てを調整します。

連携は smart-splits の初期化時に接続を始め、その接続を使い続けます。送信済みの移動要求の結果がタイムアウトなどで分からなくなった場合は、そのキー入力を消費します。その後の操作で接続を張り直します。バックエンドの検出状況は `:checkhealth smart-splits` で確認できます。
