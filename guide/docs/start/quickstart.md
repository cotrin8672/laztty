# はじめの 5 分

インストールがまだなら[インストール](install.md)を先に済ませてください。ここでは、起動してからペインを分割し、ウィンドウを閉じたあとに戻るまでを 1 度試します。

## 1. 起動する

**やること:** `laztty` を実行します。

**成功の目安:** ウィンドウが開き、シェルのプロンプトが表示されます。組み込み設定では `nu` を使い、見つからない場合はコマンドプロンプト（`%COMSPEC%`）で起動します。

## 2. 設定ファイルを作る

**やること:** `%USERPROFILE%\.config\laztty` フォルダーが無ければ作り、`%USERPROFILE%\.config\laztty\laztty.ts` を作って次の内容をそのまま保存します。

```powershell
mkdir "$env:USERPROFILE\.config\laztty" -Force
```

```ts
import { action, config, keymap } from "laztty";

config({
  font: { size: 13 },
});

keymap.set("n", "<C-S-t>", action.newTab(), { desc: "新しいタブ" });
keymap.set("n", "<C-S-d>", action.splitPane("right"), { desc: "右に分割" });
keymap.set("n", "<A-h>", action.focusPane("left"), { desc: "左のペインへ" });
keymap.set("n", "<A-l>", action.focusPane("right"), { desc: "右のペインへ" });
keymap.set("n", "<C-Tab>", action.activateTabRelative(1), { desc: "次のタブ" });
```

laztty は既定でキーを割り当てません。保存するとすぐ反映され、間違いがあれば画面下端にエラーが出て直前の設定で動き続けます。エディターの補完を効かせる方法は[設定](../customize/config.md)を参照してください。

**成功の目安:** 文字が少し大きくなり、画面下端にエラーが出ません。

## 3. ペインを分割して移動する

**やること:** `Ctrl+Shift+D` を押して右に分割し、`Alt+H` と `Alt+L` でペインを移動します。`Ctrl+Shift+T` で新しいタブも開き、`Ctrl+Tab` で元のタブに戻ります。

**成功の目安:** 画面が左右 2 つのペインに分かれ、入力するペインが切り替わります。

タブ一覧は既定では表示されません。出したいときは[サイドバー](../customize/sidebar.md)のページへ進んでください。

## 4. ウィンドウを閉じて戻る

**やること:** ウィンドウの上端にポインターを合わせると出る × ボタンか Alt+F4 で閉じてから、別のシェルで `laztty session list` を実行して名前を調べます。続けて `laztty session attach 名前` を実行します。

**成功の目安:** 閉じる前の作業がそのまま表示されます。閉じても中のプログラムは動き続けます。

## 5. 次に読むページ

| ページ | 内容 |
| --- | --- |
| [コピーモード](../use/copy-mode.md) | マウスを使わずに履歴を移動・検索・コピーする |
| [サイドバー](../customize/sidebar.md) | タブ一覧やメーターを TSX で組み立てる |
| [設定](../customize/config.md) | フォント、配色、シェルなどを変える |
| [キーを割り当てる](../customize/keymap.md) | キーを押したときの操作を決める |
| [状態とイベント](../reference/api.md) | タブやペインの状態を読み、変化に反応する |
