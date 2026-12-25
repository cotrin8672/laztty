# 設定の基本

設定は TypeScript で書きます。変えたい項目だけを書けば、ほかの項目は既定値のままです。

## 設定ファイルの場所

既定では `%USERPROFILE%\.config\laztty\laztty.ts` を読み込みます。`XDG_CONFIG_HOME` が設定されているときは、その下の `laztty\laztty.ts` を使います。

別のファイルで試すときは `laztty --config-file .\sample.ts` で起動します。設定を読み込まずに起動するときは `laztty --no-config` を使います。

## よく変える項目

`config()` に変えたい項目だけを渡します。

```ts
import { config } from "laztty";

config({
  font: { size: 13 },
  colors: {
    foreground: "#e6e9ef",
    background: "#16181a",
  },
  cursor: { style: "bar", blink: true },
  window: { backdrop: "none" },
  shell: { program: ["nu"] },
  scroll: { historyLines: 20000 },
});
```

すべての項目と既定値は、エディターの補完か[型定義](../types/laztty.d.ts)で確かめられます。

| グループ | 変えられるもの |
| --- | --- |
| `shell` | 起動するシェル、追加の環境変数、色出力、ランチャー、再開の扱い |
| `font` | フォントファミリー、サイズ、行高、ズーム |
| `window` | 初期の行数と列数、枠、背景素材、不透明度、余白、タイトルバーの色 |
| `colors` | 文字色、背景色、ANSI 色、カーソル色、選択色、分割線の色 |
| `cursor` | 形、点滅、点滅の間隔、移動時の残像 |
| `scroll` | 保存する履歴の行数、ホイール 1 目盛りの行数 |
| `selection` | 選択時の自動コピー、単語の区切り文字 |
| `clipboard` | OSC 52 の読み取り方針 |
| `mouse` | 修飾キーなしの補助ボタンを端末へ送るか |
| `bell` | ベル通知の方法 |
| `images` | 画像のローカル転送、画像の保存上限 |
| `sidebar` | 左サイドバーの幅と内容 |

## ファイルを分ける

色やキー割り当ては別のファイルに分けられます。`./colors.ts` から export して import します。

```ts
// colors.ts
import type { Colors } from "laztty";

export const colors: Colors = {
  foreground: "#e6e9ef",
  background: "#16181a",
};
```

```ts
// laztty.ts
import { config } from "laztty";
import { colors } from "./colors";

config({ colors });
```

使えるのは設定ファイルと同じフォルダー以下のファイルだけです。npm パッケージは直接 import できません。

## エディターで補完する

`laztty.d.ts` は設定フォルダーの `types/` に、`tsconfig.json` は設定フォルダーの直下 (`laztty.ts` と同じ場所) に置くと、エディターの補完と型チェックが効きます。[laztty.d.ts](../types/laztty.d.ts) と [tsconfig.json](../types/tsconfig.json) をコピーして使います。

```text
.config/laztty/
├─ laztty.ts
├─ tsconfig.json
└─ types/
   └─ laztty.d.ts
```

設定ファイルでは `enum`、`namespace`、デコレーター、`#private` は使えません。`Intl`、`Proxy`、`fetch` もありません。外部と通信するときは `exec` でコマンドを呼びます。

## いつ反映されるか

| 反映のタイミング | 具体的な項目 |
| --- | --- |
| 保存時に反映（セッションで共有） | 端末の色（`colors.foreground`、`colors.background`、`colors.ansi`、`colors.brights`、`colors.cursor*`）、`cursor.style`、`cursor.blink` |
| 保存時に反映（ウィンドウごと） | 端末の色以外の `colors`、`cursor.blinkInterval`、`cursor.jumpTrail`、`font`、`window.backdrop`、`sidebar`、キー割り当て |
| 起動時だけ | `window.cols`、`window.rows`、`window.startMaximized` |
| 新しいペインから | `shell.program`、`shell.env`、`scroll.historyLines`、`images.allowLocalMedia`、`images.storageMiB` |
| セッションの作成時と復旧時 | `shell.resume` |

複数ウィンドウで同じセッションを開いているとき、端末の色とカーソルは最も古いウィンドウの設定が使われます。`shell.program` と `images` は、接続先の PC で開いた最も古いウィンドウからだけ変えられます。

## 間違えたとき

設定に誤りがあると、画面下端にエラーと行番号が表示されます。端末は直前の設定で動き続けます。
