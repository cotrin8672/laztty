# Neovim の smart-splits.nvim 連携

Neovim 0.11 以降と smart-splits.nvim v3 を使います。`laztty.exe` と同じ場所にある `integrations/neovim` を `runtimepath` に追加し、次の設定を `init.lua` に入れます。このディレクトリは配布 ZIP、Scoop、リポジトリから利用できます。[smart-splits.nvim v3 のインストールとキー設定](https://github.com/smart-splits-nvim/smart-splits.nvim/tree/v3.0.0#installation)

```lua
vim.opt.runtimepath:prepend(vim.fn.expand('~/scoop/apps/laztty/current/integrations/neovim'))
require('smart-splits').setup({
  mux = { backend = 'laztty.smart_splits' },
})
```

この例は Scoop の既定のインストール先を使います。ZIP を展開した場合や Scoop の配置先を変えた場合は、その `integrations/neovim` のパスを指定します。`laztty session new work -- nvim` で名前付きセッションを作るか、既存の名前付きセッションのペインで Neovim を起動します。laztty が実行ファイルのパス、セッション名、セッションの世代、ペイン ID を環境変数で渡します。

smart-splits は Neovim 内のウィンドウ間を移動します。Neovim のウィンドウ配置の端では、同じタブ内で、その方向にある laztty ペインへフォーカスを移します。移動先のペインがない場合は、smart-splits の `move.at_edge` が折り返しや分割などを処理します。リサイズでは、Neovim のウィンドウが対象の軸いっぱいに広がっているときに、現在の laztty ペインのサイズを変えます。キーが laztty 側で処理される場合は、Neovim に届くよう割り当てを調整します。

連携が有効な間、Neovim はペインのユーザー変数 `IS_NVIM` を `true` にします。中断（`VimSuspend`）と終了（`VimLeavePre`）で空文字列にし、再開で `true` に戻します。判定には `== 'true'` を使ってください。laztty の設定でキーに関数を割り当てると、この値を見て同じキーを Neovim とペイン移動で使い分けられます。[キーに関数を割り当てる](../../guide/docs/config/keys.md#key-functions)

連携は smart-splits の初期化時に接続を始め、その接続を使い続けます。中継プロセスの起動直後は応答を最大 1 秒待ち、最初の応答後の上限は 100 ms です。送信済みの移動要求の結果がタイムアウトなどで分からなくなった場合は、そのキー入力を消費します。その後の操作で接続を張り直します。`:checkhealth smart-splits` でバックエンドの検出状況、中継プロセスの状態と直近のエラーを確認できます。
