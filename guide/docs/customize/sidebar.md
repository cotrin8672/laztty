# サイドバーを作る

サイドバーは既定では表示されません。TSX で中身を自由に書けます。

## 用意されたサイドバーを使う

`laztty/defaults` の `DefaultSidebar` を使うと、すぐにサイドバーを表示できます。`laztty.ts` に次のように書きます。

```ts
import { config } from "laztty";
import { DefaultSidebar } from "laztty/defaults";

config({
  sidebar: {
    width: 24,
    render: DefaultSidebar,
  },
});
```

`width` は端末のセル数（表示時は最小 8 列、端末に 40 列を残せない幅では隠れます）、中の `h` や `pad` は論理ピクセルです。

タブ一覧だけを使う場合は、`laztty.ts` に次のように書きます。

```ts
import { config } from "laztty";
import { TabList } from "laztty/defaults";

config({ sidebar: { render: TabList } });
```

## キーで開閉する

`sidebar.render` を設定したウィンドウで使えます。たとえば次のキーを割り当てます。

```ts
import { action, keymap } from "laztty";

keymap.set("n", "<C-S-b>", action.toggleSidebar());
keymap.set("n", "<leader>so", action.openSidebar());
keymap.set("n", "<leader>sc", action.closeSidebar());
```

開いているときの `openSidebar()` と閉じているときの `closeSidebar()` は何もしません。閉じている間は `resizeSidebar()` を無視し、開くと直前の幅に戻ります。ウィンドウが狭くて一時的に隠れている間も開閉の指定は保持されます。設定を再読み込みすると、設定した幅で開きます。

## 自分で書く

設定フォルダーに `sidebar.tsx` を作り、`laztty.ts` から import します。`sidebar.tsx` の例です。

```tsx
// sidebar.tsx
import { tabs } from "laztty";

export const Sidebar = () => (
  <col w="full" h="full" pad={8} gap={8}>
    <text size={11} color="#7f849c">laztty</text>
    <col w="full" grow={1} gap={4} scrollY>
      {tabs.list().map((tab) => (
        <row key={tab.id} w="full" h={32} px={10} radius={8} align="center"
          fill={tab.active ? "#313244" : undefined} hover="#45475a"
          onPress={() => tab.activate()}>
          <text size={12} truncate>{tab.title || tab.program}</text>
        </row>
      ))}
    </col>
  </col>
);
```

`laztty.ts` 側では、この `Sidebar` を `render` に指定します。

```ts
import { config } from "laztty";
import { Sidebar } from "./sidebar";

config({
  sidebar: {
    width: 24,
    render: Sidebar,
  },
});
```

- `grow={1}`: 余った空間を広げ、サイドバーの残りの高さを埋めます。
- `scrollY`: 中身があふれたら縦にスクロールできるようにします。
- `scrollIntoView`: `key` を持つ要素を表示範囲へスクロールします。`false` から `true` に変わったとき、または対象の要素が変わったときだけ働きます。
- `onPress`: 押されたときの処理です。`tab.activate()` でそのタブに切り替わります。

`tab.title` はシェルがタイトルを設定するまで空文字列になることがあります。`tab.title || tab.program` のようにすると空でも表示できます。

## 下に固定する

`grow={1}` の要素の後ろに置いたものは下端に付きます。短い例です。

```tsx
export const Sidebar = () => (
  <col w="full" h="full" pad={8} gap={8}>
    <col w="full" grow={1} scrollY>
      {/* タブ一覧 */}
    </col>
    <text size={11} color="#7f849c">laztty</text>
  </col>
);
```

## 定期的に更新する

外部コマンドの結果を表示する例です。`usage-meter.tsx` を作ります。`my-usage` は `{"percent": 42}` を出力する自分のコマンドです。

```tsx
// usage-meter.tsx
import { exec } from "laztty";

let percent = 0;

async function refresh() {
  const result = await exec(["my-usage", "--json"]).catch(() => undefined);
  if (result?.code === 0) percent = JSON.parse(result.stdout).percent;
}

refresh();
setInterval(refresh, 60_000);

export const UsageMeter = () => (
  <col w="full" gap={4}>
    <text size={11} color="#7f849c">使用量</text>
    <box w="full" h={8} radius={4} fill="#313244">
      <box w={`${percent}%`} h="full" radius={4} fill="#89b4fa" />
    </box>
  </col>
);
```

コマンドが見つからないと `exec` は失敗します。`sidebar.tsx` で import し、外側の `<col>` の最後（`grow={1}` の要素の後ろ）に `<UsageMeter />` を置きます。`tabs`・`panes`・`session`・`window` の状態が変わったときと、タイマー・`exec`・`onPress`・`onHover`・イベントの処理が終わったときに描き直されます。ウィンドウごとに実行されます。

## 使える要素

| 要素 | 役割 |
| --- | --- |
| `col` | 子要素を縦に並べる |
| `row` | 子要素を横に並べる |
| `box` | 背景や枠線を付けられる箱 |
| `text` | 文字を描画する。`size`・`color`・`truncate` を指定できる |
| `spacer` | 余白を確保する |
| `rich` | 文字列と `{ text, color, bold, italic, underline, strike }` などの部分装飾を混在させる |
| `virtualList` | `count`、`estimatedRowHeight`、`renderRow` で表示範囲の行を組み立てる |
| `icon` | 単色の SVG アイコンを指定色で描く。既定は 16 論理ピクセル |
| `svg`、`image` | SVG 本文または画像のデータ URL を描く。既定は 32 論理ピクセル |
| `rule`、`hairline` | 太さを指定する水平線、または細い区切り線 |
| `canvas` | 子を左上原点に重ねる。サイズは `w` と `h` で指定する |
| `rect`、`circle`、`line`、`path` | 四角形、円、線分、SVG パスを描く |
| `lottie` | Lottie JSON 文字列を再生する。既定は 64 論理ピクセル、等速、繰り返し |

使える属性は、エディターの補完か[型定義](../types/laztty.d.ts)の `BoxProps` と `TextProps` で確かめられます。

## SVG と画像を使う

```tsx
import { action } from "laztty";
const logo = '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10" fill="#89b4fa"/><circle cx="12" cy="12" r="5" fill="#313244"/></svg>';

const plus = '<svg viewBox="0 0 24 24"><path fill="currentColor" d="M10 2h4v8h8v4h-8v8h-4v-8H2v-4h8Z"/></svg>';

export const Header = () => (
  <row gap={8} align="center">
    <svg src={logo} size={28} />
    <icon src={plus} size={18} color="#89b4fa" onPress={() => action.newTab()} />
  </row>
);
```

`virtualList` は行の内容を再利用します。件数が同じままタイトルや選択が変わるときは `version` を更新するか、`rowVersions` で変更した行を示してください。継続して再生する `lottie` は、行の再利用で再生位置が失われることがあるためリストの外に置いてください。

`src` に SVG 文字列を返す TS 関数を渡す場合は `src={makeIcon()}` と書きます。[Bun を使って npm パッケージを読み込む](config.md)こともできます。設定フォルダーで `bun add @iconify-icons/lucide` を実行した場合、上の例の `plus` を次のコードで置き換えられます。Bun を使わない場合は SVG をファイルに書き出して相対パスで読み込めます。

```typescript
import terminal from "@iconify-icons/lucide/terminal";
const plus = `<svg viewBox="0 0 ${terminal.width} ${terminal.height}">${terminal.body}</svg>`;
```

自分の画像を使うには `import logo from "./logo.svg";` で上の `const logo` を置き換えます。写真を加えるなら `import photo from "./avatar.png";` で読み込み、`<image src={photo} size={24} fit="cover" radius={12} />` と書きます。

相対 import した SVG は本文、PNG・JPEG・WebP はデータ URL になります。設定ファイルと同じく 1 ファイル 1 MiB までで、変更を監視します。`src="./logo.svg"` という文字列だけではファイルを読みません。画像は先頭フレームを表示します。`fit` は全体を収める `"contain"` と領域を満たす `"cover"` から選べます。SVG の `size` は表示倍率をかける前の描画解像度の基準にもなります。

`icon` には Rune が検証できる単純な図形の SVG（64 KiB まで）を使います。複数の色を保つには `svg` が使えます。どちらも Rune が描画し、ブラウザー固有の機能には対応しません。

## 図形とアニメーション

```tsx
export const Meter = () => (
  <col gap={6}>
    <rich>CPU {{ text: "72%", bold: true, color: "#a6e3a1" }}</rich>
    <canvas w={120} h={20} clip>
      <rect x={0} y={6} width={120} height={8} r={4} color="#313244" />
      <line x1={4} y1={10} x2={86} y2={10} strokeWidth={8} color="#a6e3a1" />
      <circle cx={86} cy={10} r={6} color="#ffffff" />
    </canvas>
    <rule thickness={1} color="#45475a" />
  </col>
);
```

座標は論理ピクセルです。`<path d="M2 2L12 12L22 2" strokeWidth={2} />` は線を描き、`strokeWidth` を省くと塗りつぶします。パスは 64 KiB までです。

Lottie は `import animation from "./loading.json"` として、`<lottie src={JSON.stringify(animation)} size={32} speed={1.5} />` で使えます。`paused` で一時停止、`repeat={false}` で一回再生にします。外部素材を必要としないアニメーションを使ってください。

## 表示がおかしいとき

描画に失敗すると、サイドバーの中にエラーと行番号が出ます。端末はそのまま使えます。
