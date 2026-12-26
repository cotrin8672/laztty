# Neovim 連携

## 名前付きセッションでの作業再開

Neovim 0.11 以降の TUI で使えます。laztty 側の `laztty.ts` で再開を `"ask"` に有効にします。

```ts
import { config } from "laztty";

config({ shell: { resume: "ask" } });
```

`init.lua` の先頭で次のモジュールを読み込みます。プラグインが子プロセスを起動する前に初期化してください。smart-splits の設定とは独立しています。

```lua
vim.opt.runtimepath:prepend(vim.fn.expand('~/scoop/apps/laztty/current/integrations/neovim'))
require('laztty.resume').setup()
```

ZIP 版では展開先の `integrations/neovim` を指定します。`laztty session new work -- nvim` で起動するか、ローカルの名前付きセッションのシェルで Neovim を起動します。`OSC7577_TOKEN` がない場合は何もしません。ある場合は Lua に取り込み、以後の子プロセスに渡らないよう環境から削除します。

起動時とバッファ・作業ディレクトリなどの変更後、Neovim が `stdpath('state')/laztty/resume/nvim-<PID>-<乱数>/session.vim` にインスタンス別のセッションを保存します。書き込みが完了してから `nvim -S <絶対パス>` と作業ディレクトリを OSC 7577 で報告します。復旧時は `laztty session recover work` で表示される実行先とファイルを確認してください。`-S` は Vim スクリプトを実行するため、信頼できるファイルだけを開いてください。

保存対象はファイル名、ウィンドウ配置、タブなどです。未保存の編集内容、ターミナル内のプロセス、マッピングやグローバル変数は復元しません。ファイル名や作業ディレクトリを保存したくない環境では、このモジュールを読み込まないでください。

正常な終了を `ExitPre`、`VimLeave`、終了コードと `v:dying` から確認したときにだけ、候補の削除を通知してこのインスタンスの保存ファイルを削除します。強制終了や判別できない終了ではファイルを残し、候補の扱いを laztty の所有者監視に委ねます。次回以降の起動時、最終更新から30日を過ぎ、元のプロセスが存在しない保存領域を回収します。

開発時はリポジトリのルートで `uv run --script tools/check_neovim_resume_windows.py` を実行すると、一時領域と ConPTY を使って複数起動、正常終了と中断、保存ファイルからのバッファ復元を検証できます。`--nvim` で検証する実行ファイルを指定できます。

## smart-splits.nvim 連携

Neovim 0.11 以降と smart-splits.nvim v3 を使います。`laztty.exe` と同じ場所にある `integrations/neovim` を `runtimepath` に追加し、次の設定を `init.lua` に入れます。このディレクトリは配布 ZIP、Scoop、リポジトリから利用できます。[smart-splits.nvim v3 のインストールとキー設定](https://github.com/smart-splits-nvim/smart-splits.nvim/tree/v3.0.0#installation)

```lua
vim.opt.runtimepath:prepend(vim.fn.expand('~/scoop/apps/laztty/current/integrations/neovim'))
require('smart-splits').setup({
  mux = { backend = 'laztty.smart_splits' },
})
```

この例は Scoop の既定のインストール先を使います。ZIP を展開した場合や Scoop の配置先を変えた場合は、その `integrations/neovim` のパスを指定します。`laztty session new work -- nvim` で名前付きセッションを作るか、既存の名前付きセッションのペインで Neovim を起動します。laztty が実行ファイルのパス、セッション名、セッションの世代、ペイン ID を環境変数で渡します。

smart-splits は Neovim 内のウィンドウ間を移動します。Neovim のウィンドウ配置の端では、同じタブ内で、その方向にある laztty ペインへフォーカスを移します。移動先のペインがない場合は、smart-splits の `move.at_edge` が折り返しや分割などを処理します。リサイズでは、Neovim のウィンドウが対象の軸いっぱいに広がっているときに、現在の laztty ペインのサイズを変えます。キーが laztty 側で処理される場合は、Neovim に届くよう割り当てを調整します。

連携が有効な間、Neovim はペインのユーザー変数 `IS_NVIM` を `true` にします。中断（`VimSuspend`）と終了（`VimLeavePre`）で空文字列にし、再開で `true` に戻します。判定には `== 'true'` を使ってください。laztty の設定でキーに関数を割り当てると、この値を見て同じキーを Neovim とペイン移動で使い分けられます。[キーに関数を割り当てる](../../guide/docs/customize/keymap.md#key-functions)

連携は smart-splits の初期化時に接続を始め、その接続を使い続けます。中継プロセスの起動直後は応答を最大 1 秒待ち、最初の応答後の上限は 100 ms です。送信済みの移動要求の結果がタイムアウトなどで分からなくなった場合は、そのキー入力を消費します。その後の操作で接続を張り直します。`:checkhealth smart-splits` でバックエンドの検出状況、中継プロセスの状態と直近のエラーを確認できます。
