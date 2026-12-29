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

使える属性は、エディターの補完か[型定義](../types/laztty.d.ts)の `BoxProps` と `TextProps` で確かめられます。

## 表示がおかしいとき

描画に失敗すると、サイドバーの中にエラーと行番号が出ます。端末はそのまま使えます。
