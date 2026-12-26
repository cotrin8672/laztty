# イベント { #events }

`on` でイベントハンドラを登録し、戻り値を呼ぶとその登録を解除します。ハンドラは設定ファイルの評価中にだけ登録できます。複数登録すると登録順に呼ばれ、同じイベントに複数のハンドラを置いても前の登録は置き換わりません。

```ts
import { action, on } from "laztty";

on("userVarChanged", (event) => {
  if (event.name === "laztty_cmd" && event.value === "split-right") {
    return action.splitPane("right");
  }
});
```

ペインのプログラムが `OSC 1337;SetUserVar` で `laztty_cmd=split-right`（Base64 エンコード済み）を送ると右へ分割する例です。`userVarChanged` は登録しただけで、名前を指定せずすべてのユーザー変数変更を受け取ります。対象は、フォーカス中のウィンドウで選択しているペインだけです。同じ値の連続通知も個別に処理されます。

| 名前 | いつ | 受け取る値 |
| --- | --- | --- |
| `commandFinished` | コマンドの終了通知を受け取ったとき | `{ pane, exitCode }` |
| `userVarChanged` | ユーザー変数が変わったとき | `{ pane, name, value }` |

`pane` は `id` と `userVars` を持つペイン情報です。`userVars` にはその時点でペインのプログラムが設定しているユーザー変数が入り、設定されていない名前は含まれません。`value` は Base64 デコード後の UTF-8 文字列、`exitCode` はシェルが OSC 133 で通知した終了コードの整数です。

`commandFinished` を受け取るには、シェルが OSC 133 を送る設定が必要です（[シェル統合](../use/shell-integration.md)）。

```ts
import { action, on } from "laztty";

on("commandFinished", (event) => {
  if (event.exitCode !== 0) {
    return action.setCursorColor("#f07878");
  }
  return action.setCursorColor();
});
```

コマンドが失敗したらカーソルを赤くし、成功したら通常の色に戻す例です。

## 実行の約束

- ハンドラがアクションを返すと、そのアクションを実行します。`undefined` を返すと何もしません。`null` はエラーになります。
- ハンドラは `Promise`（`async` 関数）を返せません。実行時間の上限は 1 回 100 ms です。1 つのイベントで呼ばれるハンドラ全体でも上限は 100 ms で、使い切ると残りのハンドラは呼ばずにエラーを表示します。
- エラーや時間切れでは画面下端にエラーを表示します。返したアクションの実行に失敗した場合もエラーを表示します。
- 未処理のイベントは 256 件まで保持し、1 回の起床で最大 16 件、合計 4 ms まで処理します。
- 対象はフォーカス中のウィンドウで選択しているペインだけです。フォーカスを失うと保留中のイベントは破棄されます。
- 設定を再読み込みすると、そのウィンドウの登録は新しい設定に置き換わります。

キー入力に関数を割り当てる方法は[キーを割り当てる](../customize/keymap.md#key-functions)を参照してください。旧 Lua 設定の `on_user_var_set` と `on_command_finished` からの移行は [Lua から移行する](../customize/migrate-from-lua.md)にあります。
