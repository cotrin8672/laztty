# キーを割り当てる

laztty のキー割り当ては既定では空です。`keymap.set()` で、押すキーと実行するアクションを登録します。

## 基本の例

```ts
import { action, keymap } from "laztty";

keymap.set("n", "<C-S-t>", action.newTab());
keymap.set("n", "<F8>", action.splitPane("right"));
keymap.set("n", "<F9>", action.reloadConfig());
keymap.set("n", "<A-h>", action.focusPane("left"));
```

使えるアクションの一覧は、エディターの補完か[型定義](../types/laztty.d.ts)の `Actions` で確かめられます。

## キーの書き方

`keymap.set(mode, lhs, rhs, opts?)` の `lhs` に押すキー、`rhs` に実行する操作を書きます。`"n"` と `""` は通常の割り当てで、それ以外の名前はキーテーブルです。モードは配列でも渡せます。`i`・`v`・`x`・`s`・`o`・`t`・`c` は名前に使えません。`"<C-x>t"` は Ctrl+X の後に T を押す 2 打鍵を表します。

| 指定 | 意味 |
| --- | --- |
| 修飾キー | `<C-x>` は Ctrl、`<S-x>` は Shift、`<A-x>` は Alt、`<D-x>` は Windows キー |
| 特殊キー | `<CR>`、`<Esc>`、`<BS>`、`<Del>`、`<Tab>`、`<Space>`、`<Up>`、`<Down>`、`<Left>`、`<Right>`、`<Home>`、`<End>`、`<PageUp>`、`<PageDown>`、`<Insert>`、`<F1>`〜`<F24>` |
| 記号 | `<lt>` は `<`、`<Bslash>` はバックスラッシュ、`<Bar>` は縦線 |

山括弧の中は大文字と小文字を区別しません。`rhs` に文字列を渡すと、文字ではなくキー列としてペインへ送られます。たとえば `"<CR>"` は Enter を送ります。書いたとおりの文字を送るには `action.sendText("<CR>")` を使います。

## Leader を使う

`keymap.leader` を先に設定すると、`<leader>` がそのキーに展開されます。既定はバックスラッシュです。続くキーを待つ時間は `keymap.timeout`（ミリ秒、既定は 1000）で変えられます。

```ts
import { action, keymap } from "laztty";

keymap.leader = "<C-Space>";
keymap.timeout = 700;

keymap.set("n", "<leader>t", action.newTab(), { desc: "新しいタブ" });
keymap.set("n", "<leader>s", action.splitPane("right"), { desc: "右に分割" });
```

この例では Ctrl+Space の後に T を押すと新しいタブが開きます。`<leader>` は割り当てを登録する時点で展開されるので、`keymap.leader` は `keymap.set()` より先に書きます。

## キーをまとめて切り替える (キーテーブル)

`"n"` と `""` 以外のモード名はキーテーブルになります。`action.activateKeyTable()` で有効にすると、そのキーテーブルの割り当てが優先されます。表にないキーは通常の割り当てとして扱われます。

```ts
import { action, keymap } from "laztty";

keymap.set("resize", "h", action.resizePane("left", 2));
keymap.set("resize", "l", action.resizePane("right", 2));
keymap.set("resize", "<Esc>", action.popKeyTable());
keymap.set("n", "<F6>", action.activateKeyTable("resize", { oneShot: false }));
```

`oneShot` を `false` にすると、解除するまでキーテーブルが続きます。Esc に割り当てた `action.popKeyTable()` で通常の割り当てに戻ります。`oneShot` の既定値は `true` で、1 回のキー操作で解除します。

## 条件で動きを変える { #key-functions }

`rhs` に関数を渡すと、キーを押すたびにフォーカス中のペインの状態を受け取れます。`event.pane.userVars` には、ペインのプログラムが設定したユーザー変数が入ります。

```ts
import { action, keymap } from "laztty";

keymap.set("n", "<C-h>", (event) => {
  if (event.pane.userVars.IS_NVIM === "true") {
    return "pass";
  }
  return action.focusPane("left");
});
```

`"pass"` を返すとキーがペインへ送られ、Neovim のペインでは Ctrl+h を Neovim が受け取ります。何も返さないと（`undefined`）キーは消費されます。`null` はエラーです。関数は `Promise`（`async` 関数）を返せません。関数が `script.timeLimit`（既定 100 ms）を超えるかエラーになると、エラーが表示されキーはペインへ送られます。返したアクションの実行に失敗したときは、エラーを表示してキーを消費します。

- `event.pane.userVars` は、ペインのプログラムが `OSC 1337;SetUserVar` で設定した値を Base64 デコードした文字列です。設定されていない名前は `undefined` です。
- 関数を割り当てていないキーは関数を呼び出しません。WebView にフォーカスがあるときは関数を呼ばず、ページへキーを渡します（Leader の後やキーテーブル内のキーは消費します）。
- smart-splits.nvim 連携は Neovim の中断・終了時に `IS_NVIM` を空文字列にします。`"true"` 以外の文字列を真と扱わないため、`if (event.pane.userVars.IS_NVIM)` ではなく `=== "true"` で判定してください。Neovim が終了処理を経ずに終わっても、シェルが OSC 133 のプロンプト開始を送るとそのペインの `IS_NVIM` を消します。

## 割り当てを消す・調べる

`keymap.del(mode, lhs)` で割り当てを消し、`keymap.list(mode?)` で登録済みの割り当てを調べられます。

```ts
import { keymap } from "laztty";

keymap.set("n", "<F8>", "<CR>");
keymap.del("n", "<F8>");
const bindings = keymap.list("resize");
```

`keymap.list()` をモードなしで呼ぶと、すべてのモードの割り当てを返します。

## オプション

| 名前 | 意味 |
| --- | --- |
| `desc` | コマンドパレットに表示する説明 |
| `unique` | 同じモードとキーに既存の割り当てがあればエラーにする |
| `nowait` | キー列の続きを待たずに確定する |

コマンドパレットは、`action.commandPalette()` を割り当てたキーで開きます。

たとえば `keymap.set("n", "<C-x>", action.closePane(), { nowait: true })` とすると、`<C-x>` で始まる 2 打鍵の割り当てがあっても続きを待たずに実行します。
