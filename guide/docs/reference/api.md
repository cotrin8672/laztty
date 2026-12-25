# 状態とイベント

設定からタブやペインの状態を読み、変化に反応して操作を実行できます。ここでは状態の読み取り、イベントの購読、アクションの実行、外部コマンドの起動を説明します。

## 状態を読む

状態は同期で取得でき、表示中の値をすぐに返します。次の 4 つを使います。

| 書き方 | 分かること |
| --- | --- |
| `tabs.list()` / `tabs.active()` | 全タブの一覧、アクティブなタブ |
| `panes.active()` | アクティブなペイン |
| `session.name` | セッション名 |
| `window.focused` / `window.cols` / `window.rows` | フォーカスの有無、端末の列数と行数 |

```ts
import { tabs, panes, window } from "laztty";

const activeTitle = tabs.active()?.title;
const cwd = panes.active()?.cwd;
const cols = window.cols;
```

タブの `cwd`・`program`・`status`・`progress` は、そのタブで選択中のペインの値です。

### Tab のフィールド

| フィールド | 型 | 内容 |
| --- | --- | --- |
| `id` | `number` | タブの ID |
| `index` | `number` | 0 始まりの番号 |
| `active` | `boolean` | アクティブなタブか |
| `title` | `string` | 選択中のペインのタイトル |
| `cwd` | `string` | 選択中のペインの作業フォルダー |
| `program` | `string` | 選択中のペインの実行プログラム |
| `sshHost` | `string` または `undefined` | SSH 接続先のホスト名 |
| `status` | `string` または `undefined` | プログラムが知らせた状態の表示用文字列 |
| `progress` | `Progress` または `undefined` | 選択中のペインの進捗 |
| `activate()` | `void` | このタブをアクティブにする |
| `close(options?)` | `void` | このタブを閉じる（`confirm` の既定は `true`） |

`Progress` は `state`（`"normal"`・`"error"`・`"indeterminate"`・`"paused"`）と `percent`（`number`、省略されることがあります）を持ちます。

### Pane のフィールド

| フィールド | 型 | 内容 |
| --- | --- | --- |
| `id` | `number` | ペインの ID |
| `title` | `string` | ペインのタイトル |
| `cwd` | `string` | 作業フォルダー |
| `program` | `string` | 実行プログラム |
| `sshHost` | `string` または `undefined` | SSH 接続先のホスト名 |
| `userVars` | `Readonly<Record<string, string>>` | OSC 1337;SetUserVar で設定されたユーザー変数 |

## イベントに反応する { #events }

`on` でイベントハンドラを登録し、戻り値を呼ぶと解除します。ハンドラがアクションを返すと、そのアクションを実行します。

```ts
import { action, on } from "laztty";

on("userVarChanged", (event) => {
  if (event.name === "laztty_cmd" && event.value === "split-right") {
    return action.splitPane("right");
  }
});
```

ペインのプログラムが `OSC 1337;SetUserVar` で `split-right` を送ると右へ分割する例です。

| 名前 | いつ | 受け取る値 |
| --- | --- | --- |
| `commandFinished` | コマンドの終了通知を受け取ったとき | `{ pane, exitCode }` |
| `userVarChanged` | ユーザー変数が変わったとき | `{ pane, name, value }` |
| `tabsChanged` | タブの一覧が変わったとき | `{ tabs }` |
| `focusChanged` | フォーカスの状態が変わったとき | `{ focused }` |

`commandFinished` と `userVarChanged` は、フォーカス中のウィンドウで選択中のペインだけが対象です。`commandFinished` を受け取るには、シェルが OSC 133 を送る設定が必要です（[シェル統合](../use/shell-integration.md)）。

## アクションを実行する

キー割り当てとイベントでは、ハンドラの戻り値としてアクションを返します。タイマーや UI のコールバックなど戻り値を返せない場所では、`run` にアクションを渡します。async 関数の中では `run` を使います。

```ts
import { action, on, run } from "laztty";

on("commandFinished", (event) => {
  if (event.exitCode !== 0) {
    setTimeout(() => run(action.setCursorColor()), 3000);
    return action.setCursorColor("#f07878");
  }
});
```

コマンドが失敗したらカーソルを赤くし、3 秒後に元に戻す例です。

アクションは `action` の関数で生成します（例: `action.newTab()`、`action.splitPane("right")`）。

## 外部コマンドを実行する

`exec` は外部コマンドをシェルを介さずに実行し、終了コードと出力を返します。設定を開いているウィンドウごとに実行されます。コマンドが見つからない場合と時間切れでは Promise が失敗します。0 以外の終了コードは失敗ではなく `code` で分かります。

```ts
import { exec } from "laztty";

async function gitStatus(): Promise<string> {
  const { code, stdout, stderr } = await exec(["git", "status", "--short"], {
    cwd: "C:\\work\\project",
    timeout: 5000,
  });

  return code === 0 ? stdout : stderr;
}
```

オプションは次のとおりです。

| オプション | 型 | 既定値 | 内容 |
| --- | --- | --- | --- |
| `cwd` | `string` | 未指定 | 作業フォルダー |
| `env` | `Readonly<Record<string, string>>` | 未指定 | 追加の環境変数 |
| `stdin` | `string` | 未指定 | 標準入力へ渡す文字列 |
| `timeout` | `number` | `10000` | タイムアウト（ミリ秒、1 以上の整数） |

戻り値の型は `Promise<{ code: number; stdout: string; stderr: string }>` です。

| フィールド | 内容 |
| --- | --- |
| `code` | 終了コード |
| `stdout` | 標準出力 |
| `stderr` | 標準エラー出力 |

シェルを介さないため、`|` や `%VAR%` は使えません。使いたい場合は `["cmd.exe", "/c", "..."]` のようにシェルを指定します。
