# 設定の基本

設定は TypeScript で書きます。変えたい項目だけを書けば、ほかの項目は既定値のままです。

## 設定ファイルの場所

既定では `%USERPROFILE%\.config\laztty\laztty.ts` を読み込みます。`XDG_CONFIG_HOME` が空でないときは、その下の `laztty\laztty.ts` を使います。`laztty.tsx` も置けます。

別のファイルで試すときは `laztty --config-file .\sample.ts` で起動します。`--config-file` に存在しないファイルを指定するとエラーです。設定を読み込まずに起動するときは `laztty --no-config` を使います。`--no-config` と `--config-file` を両方指定した場合は後ろの指定が優先されます。

ファイルがない場合、空の場合、`config({})` だけの場合、`--no-config` では同じ既定値を使います。組み込みの既定のシェルは `nu` で、見つからない場合は `%COMSPEC%`（未設定時は `cmd.exe`）を使います。Windows が Acrylic 背景を有効にできない場合は不透明表示へフォールバックします。

`--font`・`--font-size`・`--background`・`--opacity`・`--decorations` を指定すると、設定ファイルの対応する項目より優先されます。

旧 `laztty.lua` は読み込めません。設定を移す手順は [Lua から移行する](migrate-from-lua.md) を参照してください。

## よく変える項目

`config()` に変えたい項目だけを渡します。

```ts
import { config } from "laztty";
import { catppuccinLatte, catppuccinMocha } from "laztty/themes";

config({
  font: { size: 13 },
  theme: { light: catppuccinLatte, dark: catppuccinMocha },
  cursor: { style: "bar", blink: true },
  window: { backdrop: "none" },
  shell: { program: ["nu"] },
});
```

すべての項目と既定値は、エディターの補完か[型定義](../types/laztty.d.ts)で確かめられます。設定テーブルにない項目名を書くとエラーになります。

| グループ | 変えられるもの |
| --- | --- |
| `shell` | 起動するシェル、環境変数、色出力、ランチャー、再開の扱い |
| `font` | フォントファミリー、サイズ、ズーム、合成太字、合字 |
| `window` | 初期の行数と列数、最大化、アニメーション、枠、背景素材、不透明度、タイトルバーの色 |
| `theme` | 配色テーマ（文字色、背景色、ANSI 色、カーソル色、選択色、分割線の色）。ライト/ダークの組も指定できる |
| `cursor` | 形、点滅、点滅の間隔、移動時の残像 |
| `clipboard` | OSC 52 の読み書き方針、選択時の自動コピー |
| `mouse` | 補助ボタンの報告、履歴でのホイール速度 |
| `history` | 履歴の行数 |
| `selection` | マウスの単語選択の区切り文字 |
| `images` | 画像のローカル転送、画像の保存上限 |
| `sidebar` | 左サイドバーの幅と内容 |
| `script` | スクリプトの実行時間の上限 |

## ファイルを分ける

自作のテーマやキー割り当ては別のファイルに分けられます。`./theme.ts` から export して import します。

```ts
// theme.ts
import type { Theme } from "laztty";
import { lazttyDark } from "laztty/themes";

export const mine: Theme = { ...lazttyDark, background: "#000000" };
```

```ts
// laztty.ts
import { config } from "laztty";
import { mine } from "./theme";

config({ theme: mine });
```

使えるのは静的な `import` だけです。設定から直接 `require()` や動的な `import()` は使えません。相対パスは設定フォルダー以下に限定されます。

### Bun で npm パッケージを使う

設定フォルダーで `bun add @iconify-icons/lucide clsx` を実行すると、次のようにパッケージ名やサブパスを指定できます。Bun 1.4.2 で確認しています。

```typescript
import terminal from "@iconify-icons/lucide/terminal";
import { clsx } from "clsx";

const svg = `<svg viewBox="0 0 ${terminal.width} ${terminal.height}">${terminal.body}</svg>`;
const label = clsx("Terminal", "1");
```

パッケージを使う場合だけ、設定の読み込み時に PATH 上の `bun.exe` を起動し、インストール済みの依存をまとめて変換します。自動インストールはしません。パッケージのコードは設定と同じ権限で PsychoScript が実行するため、信頼できるものを選んでください。Node.js・Bun 固有の実行時 API やブラウザーの DOM はありません。

設定フォルダーの `node_modules` 内で解決できる JavaScript と JSON が対象です。依存ファイルやマニフェストも変更監視に含まれます。設定と依存を合わせて 256 ファイル、各ファイルと Bun の出力はそれぞれ 1 MiB まで、変換は 10 秒までです。アイコン集は必要なアイコンのサブパスを指定すると読み込む量を抑えられます。

## エディターで補完する

`laztty.d.ts` と `defaults.tsx` は設定フォルダーの `types/` に、`tsconfig.json` は設定フォルダーの直下 (`laztty.ts` と同じ場所) に置くと、エディターの補完と型チェックが効きます。[laztty.d.ts](../types/laztty.d.ts) と [tsconfig.json](../types/tsconfig.json) をコピーして使います。既定のサイドバーを編集して使うときは [defaults.tsx](../types/defaults.tsx) もコピーできます。

```text
.config/laztty/
├─ laztty.ts
├─ tsconfig.json
└─ types/
   ├─ laztty.d.ts
   └─ defaults.tsx
```

設定ファイルでは `enum`、`namespace`、デコレーター、`#private` は使えません。`Intl`、`Proxy`、`fetch` もありません。外部と通信するときは、シェルやほかのプログラムを起動して結果を使います。

キー関数は `Promise`（`async` 関数）を返せません。イベントハンドラと UI の `onPress` は `async` 関数にできます。`async` 関数の中でアクションを実行するときは `run` を使います。設定の評価と各コールバックの実行時間の上限は `script.timeLimit`（既定 10 ms）、メモリ上限は 32 MiB です。UTF-8 BOM は読み飛ばします。

## 設定項目

### シェル (`shell`)

| 項目 | 型・範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `program` | `string[]`（先頭の要素は空白だけにできない実行ファイル名またはパス） | `["nu"]`、不在時は `%COMSPEC%`（未設定時は `cmd.exe`） | セッションで共有し、新しいペインから |
| `env` | 環境変数名と値の辞書 | `{}` | ホストで共有し、新しいローカルペインから |
| `colorOutput` | `"auto"` / `"always"` / `"never"` | `"always"` | セッションで共有し、新しいペインから |
| `launchMenu` | `LaunchCommand[]`（下の表を参照） | `[]` | 各ウィンドウの起動・再読み込み時にランチャーへ反映 |
| `resume` | `"off"` / `"ask"` / `"auto"` / 関数 | `"off"` | 通常権限のローカルセッションの作成時・復旧時 |

`launchMenu` の各要素は `args`（必須、先頭の要素は空白だけにできない実行ファイル名またはパス）、`cwd`（任意）、`label`（任意）を持ちます。`action.newTab()`・`action.newWindow()` に渡すコマンドも同じ形式です。

`shell.env` では既存の環境変数に追加・上書きする値を書けます。たとえば `shell: { env: { JULIA_NUM_THREADS: "8" } }` です。ホスト側で新しいローカルペインにだけ反映します。laztty が管理する識別子・TERM・COLORTERM・NO_COLOR は指定できません。`--ssh` や SSH 起動アクションのペインには適用せず、通常のローカルシェルで後から SSH を実行する場合はそのシェルの環境と SSH の設定に従います。

### フォント (`font`)

| 項目 | 型・範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `family` | 空白以外の文字を含む文字列 | `"UDEV Gothic 35NFLG"` | 各ウィンドウの起動・再読み込み時 |
| `size` | 数値 `0 < pt <= 256`（ポイント） | `11` | 各ウィンドウの起動・再読み込み時 |
| `zoomFactor` | 数値 `1.01`〜`2` | `1.1` | 各ウィンドウの起動・再読み込み時 |
| `syntheticBold` | 真偽値 | `true` | 各ウィンドウの起動・再読み込み時 |
| `ligatures` | 真偽値 | `true` | 各ウィンドウの起動・再読み込み時 |

`font.ligatures: false` では演算子の合字だけを無効にできます。結合文字や絵文字の表示は維持します。

### ウィンドウ・背景・タイトルバー (`window`) { #backdrop }

| 項目 | 型・範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `cols` | 整数 `2`〜`32767` | `80` | 起動時のみ |
| `rows` | 整数 `1`〜`32767` | `25` | 起動時のみ |
| `startMaximized` | 真偽値 | `true` | 起動時のみ |
| `motion` | `"system"` / `"off"` | `"system"` | 各ウィンドウの起動・再読み込み時 |
| `decorations` | `"resize"` / `"title-resize"` | `"resize"` | 各ウィンドウの起動・再読み込み時 |
| `backdrop` | `"acrylic"` / `"none"` | `"acrylic"` | 各ウィンドウの起動・再読み込み時 |
| `opacity` | 数値 `0`〜`1` | `"acrylic"` で `0`、`"none"` で `1` | 各ウィンドウの起動・再読み込み時 |
| `toggleOpacity` | 数値 `0`〜`1` | `0.7` | 各ウィンドウの起動・再読み込み時 |
| `titleBar.background` | `#RRGGBB` | `#181825` | 各ウィンドウの起動・再読み込み時 |
| `titleBar.surface` | `#RRGGBB` | `#313244` | 各ウィンドウの起動・再読み込み時 |
| `titleBar.accent` | `#RRGGBB` | `#89b4fa` | 各ウィンドウの起動・再読み込み時 |

`window.motion: "off"` は laztty の分割・カーソル・履歴スクロール・タイトルバーのアニメーションを無効にする指定です。`"system"` は Windows の設定に従います。

`backdrop` を `"acrylic"` にすると、Windows 11 の Desktop Acrylic がウィンドウの外周とペイン間の余白に透け、角丸ペインには薄い色が重なります。`opacity` は既定背景の不透明度で、低いほどデスクトップが透けます。`"none"` でも `opacity` を `1` 未満にすると透過背景になります。`"acrylic"` が使えない環境では不透明表示になります。

`decorations` の `"resize"` はタイトルバーなし・リサイズ枠ありで、上端にポインターを合わせるとウィンドウボタン付きのタイトルバーが下に開きます。`"title-resize"` は通常のタイトルバーと枠を表示します。

サイドバーは `sidebar` を指定したときだけ表示されます。`sidebar.width` は端末のセル数（表示時の最小は 8 列、端末には 40 列を残すためウィンドウが狭いと隠れます）で、`sidebar.render` に TSX の関数を指定します。詳しくは[サイドバーを作る](sidebar.md)を参照してください。`action.resizeSidebar()` でウィンドウごとに幅を変えられ、設定の再読み込みで設定の幅に戻ります。

Acrylic で起動したウィンドウでは、`action.toggleBackdrop()` で背景を切り替えても角丸ペインの位置と端末の行数・列数は維持されます。切り替え先の透過背景の不透明度は `toggleOpacity` で決まります。背景透過は既定背景に適用し、文字色やアプリがセルに指定した背景色は維持します。

### 配色テーマ (`theme`)

`theme` にはテーマを 1 つ渡すか、`{ light, dark }` の組を渡します。組のときは Windows のアプリモード（設定 → 個人用設定 → 色 → アプリ モード）に合わせて切り替わり、開いているウィンドウもアプリモードを変えた時点で切り替わります。既定は `{ light: lazttyLight, dark: lazttyDark }` です。

組み込みテーマは `laztty/themes` から import します。

| ライト | ダーク | 出典 |
| --- | --- | --- |
| `lazttyLight` | `lazttyDark` | laztty |
| `catppuccinLatte` | `catppuccinMocha` | Catppuccin |
| `tokyoNightDay` | `tokyoNight` | Tokyo Night |
| `gruvboxLight` | `gruvboxDark` | Gruvbox |
| `githubLight` | `githubDark` | GitHub |
| `rosePineDawn` | `rosePine` | Rosé Pine |

第三者のテーマの色は [iTerm2-Color-Schemes](https://github.com/mbadolato/iTerm2-Color-Schemes) から取っています。

テーマはただのオブジェクトなので、1 色だけ変えるときはスプレッド構文で上書きします。

```ts
import { config } from "laztty";
import { tokyoNight } from "laztty/themes";

config({
  theme: {
    ...tokyoNight,
    background: "#000000",
    palette: { ...tokyoNight.palette, red: "#ff5555" },
  },
});
```

色文字列はすべて `#RRGGBB` 形式（7 文字、16 進数 6 桁）で指定します。

| フィールド | 型 | 省略時 | 適用範囲 |
| --- | --- | --- | --- |
| `foreground` | `#RRGGBB` | 必須 | セッションで共有 |
| `background` | `#RRGGBB` | 必須 | セッションで共有 |
| `palette` | `black`〜`white`、`brightBlack`〜`brightWhite` の 16 色 | 必須（16 色すべて） | セッションで共有 |
| `cursor` | `#RRGGBB` | `foreground` | セッションで共有 |
| `cursorText` | `#RRGGBB` | `background` | セッションで共有 |
| `cursorBorder` | `#RRGGBB` | `cursor` | セッションで共有 |
| `selection` | `{ foreground?, background }` | 文字色 `foreground`、背景 `palette.brightBlack` | 各ウィンドウが描画に使用 |
| `split` | `#RRGGBB` | `palette.brightBlack` | 各ウィンドウが分割線に使用 |
| `paneFocusGlow` | `#RRGGBB` | `#8edbb4` | 各ウィンドウが Acrylic 光彩に使用 |
| `composeCursor` | `#RRGGBB` | `palette.yellow` | 各ウィンドウが Leader 待機・IME 変換中に使用 |
| `extended` | `"xterm"` \| `"generate"` | `"xterm"` | セッションで共有 |
| `name` | 文字列 | なし | 表示用。laztty は使わない |

`cursorText` はブロックカーソルに重なる文字の色、`cursor` はカーソル本体、`cursorBorder` は輪郭です。`paneFocusGlow` は Acrylic 使用時のアクティブペインの光彩色で、フォーカスを外すと消えます。`selection` は選択範囲と履歴検索の一致強調に使います。`extended: "generate"` にすると、256 色の 16〜255 番を 16 色と文字色・背景色から補間します（Ghostty の `palette-generate` と同じ計算）。256 色で塗るプログラムも、ライトテーマで暗い塊にならずテーマに合います。

端末で動くプログラムが OSC 4・10・11 などで変えた色は、テーマを切り替えても残ります。プログラムがリセット（OSC 104・110〜112）すると、そのときのテーマの色に戻ります。

### カーソル (`cursor`)

| 項目 | 型・範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `style` | `"block"` / `"bar"` / `"underline"` | `"block"` | セッション作成・復旧時と共有設定の再読み込み時 |
| `blink` | 真偽値 | `true` | セッション作成・復旧時と共有設定の再読み込み時 |
| `blinkInterval` | 1 以上の整数（ミリ秒、`0` 不可） | `500` | 各ウィンドウの起動・再読み込み時 |
| `jumpTrail` | 真偽値 | `false` | 各ウィンドウの起動・再読み込み時 |

`style` と `blink` の組み合わせが端末の初期形状になります。アプリが形状を指定したときはそちらを使います。`jumpTrail` を有効にすると、表示中の主カーソルが同じペイン内で 6 セル以上移動したときに即座に着地し、短い残像を表示します。アプリが隠したカーソルは表示しません。

### クリップボード (`clipboard`) { #clipboard }

| 項目 | 型・範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `read` | `"ask"` / `"allow"` / `"deny"` | `"ask"` | 各ウィンドウの起動・再読み込み時 |
| `write` | `"allow"` / `"deny"` | `"allow"` | 各ウィンドウの起動・再読み込み時 |
| `copyOnSelect` | 真偽値 | `true` | 各ウィンドウの起動・再読み込み時 |

ペインのプログラムは OSC 52 でクリップボードへ書き込めます。`write: "deny"` で OSC 52 の書き込みだけを拒否できます。手動コピーは引き続き使えます。Kitty のクリップボードプロトコルは別です。`copyOnSelect: false` はマウスで文字を選択しただけではクリップボードを上書きせず、コピー操作まで選択範囲を保持します。読み取り要求は、そのペインを選択してフォーカスしているウィンドウだけが受け付け、`clipboard.read` で扱いを決めます。`"ask"` は要求ごとにダイアログで確認し、`"allow"` は確認せずに読ませ、`"deny"` は常に拒否します。

確認中も画面の更新と出力は止まりません。拒否した要求、確認中に別のペインへ移った要求、ペインやウィンドウを閉じた要求には何も返しません。

```ts
import { config } from "laztty";

config({
  clipboard: {
    read: "ask",
    // "allow" で確認せずに読ませる。"deny" で常に拒否する。
  },
});
```

### マウス (`mouse`)

| 項目 | 型・範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `reportUnmodifiedAuxiliaryButtons` | 真偽値 | `false` | 各ウィンドウの起動・再読み込み時 |
| `wheelScrollLines` | 整数 `1`〜`100` | `3` | 各ウィンドウの起動・再読み込み時 |

マウス報告が有効なとき、修飾キーなしの左以外のボタンを端末へ送るかどうかを決めます。

`mouse.wheelScrollLines`（整数 1〜100、既定 3）で通常の履歴のスクロール速度を変更できます。タッチパッドのピクセル入力・アプリのマウス報告・Ctrl+ホイールのズームには適用しません。

### 履歴と単語選択 (`history` / `selection`)

`history.lines` はペインごとの履歴の物理行数の目安です。既定は 10,000 行、整数 1〜1,000,000 を指定できます。端末エンジンがページ単位で履歴を破棄するため、厳密な上限ではありません。大きくするとメモリ消費が増えます。

`selection.wordSeparators` はダブルクリックで単語を選ぶ際の区切り文字です。たとえば `" \t\n"`（空白類）だけを区切りにするとファイルパスをひとかたまりで選べます。NUL を含まない 1〜256 文字。省略時は端末エンジンの既定値です。いずれの項目もホストの設定として新しいペインに反映します（既存のペインは変更しません）。

### 画像 (`images`) { #kitty-graphics }

| 項目 | 型・範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `allowLocalMedia` | 真偽値 | `false` | セッションで共有し、新しいペインから |
| `storageMiB` | 整数 `1`〜`256` | `64` | セッションで共有し、新しいペインから |

`allowLocalMedia` はローカル PTY のペインでのファイル転送と共有メモリ転送を許可します。`--ssh` や SSH 起動アクションで開いたペインでは常に無効で、直接転送だけが使われます。ローカルシェルの中から `ssh` を起動した場合、その出力はローカルペインの設定で処理されます。

`storageMiB` は通常画面と代替画面それぞれの画像保存上限です。64 MiB を超える画像を扱うときは増やしてください。

```ts
import { config } from "laztty";

config({
  images: {
    allowLocalMedia: true,
    storageMiB: 128,
  },
});
```

### サイドバー (`sidebar`)

| 項目 | 型・範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `width` | 整数 `8`〜`65535`（端末のセル数） | `24` | 各ウィンドウの起動・再読み込み時 |
| `render` | `() => UiNode` | 必須 | 各ウィンドウの起動・再読み込み時 |

`sidebar` を省略するとサイドバーは表示されず、余白も当たり判定も残りません。`laztty/defaults` の `DefaultSidebar` を使うと既定のタブ一覧を表示できます。

### スクリプト (`script`)

| 項目 | 型・範囲 | 既定値 | 反映時期 |
| --- | --- | --- | --- |
| `timeLimit` | 整数 `5`〜`1000`（ミリ秒、CPU 時間） | `10` | 各ウィンドウの起動・再読み込み時 |

設定の読み込みと、キー関数・イベントハンドラ・タイマー・サイドバーの描画・再開関数の実行に同じ上限を使います。長くすると、その間は画面と入力が止まります。設定の読み込みが上限で時間切れになったときは 500 ms（上限がそれより大きければその値）で評価し直し、成功すれば警告を残してそのまま起動します。この場合もコールバックは `timeLimit` で測り、超えたものがあるとエラーを表示して設定を読み込み直します（そのコールバック自体は最大 500 ms まで止められません）。それでも時間切れになると上限を上げるようエラーに表示されます。

## アプリの再開候補を保存する (`shell.resume`) { #resume }

既定は `"off"` です。対応アプリが OSC 7577 で報告した再開候補を保存するには、次のように指定します。

```ts
import { config } from "laztty";

config({
  shell: {
    resume: "ask",
  },
});
```

文字列の `"ask"` はペインごとに確認し、`"off"`（省略時も同じ）は候補を登録しません。`"auto"` は、確認なしで再開してよい候補を自動で再開します（下記の条件を参照）。

どのアプリを自動で再開するかを選ぶには、文字列の代わりに関数を指定します。たとえば以下では、Claude Code と Codex のセッションだけを自動で再開し、メモ用のアプリは破棄し、ほかは確認します。

```ts
import { config } from "laztty";

const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

config({
  shell: {
    resume: (p) => {
      const name = p.executable.split("\\").pop()?.toLowerCase();
      if ((name === "claude.exe" || name === "codex.exe") && p.argv.some((a) => uuid.test(a))) {
        return "auto";
      }
      if (name === "scratch.exe") return "skip";
      return "ask";
    },
  },
});
```

関数を実行するのは `session recover` を起動したウィンドウだけです。検証済みのペインがアクティブになったとき、そのペインにつき 1 回だけ呼びます。非表示のタブにフォーカスを移しません。関数に渡るのは `executable`、`argv`（引数の配列）、`cwd`、`owner`（`"root"` または `"shell"`）です。

- `"auto"` は確認なしで再開します。ただしサーバーが `resume: "auto"` と同じ条件をもう一度確かめ、満たさない候補は確認画面になります。
- `"skip"` は再開候補を破棄して通常のシェルに戻します。
- `"ask"`、エラー、`script.timeLimit` の時間切れ、それ以外の戻り値は既存の確認画面に進みます。

スコープは復旧したウィンドウの寿命までで、他のウィンドウからの attach や設定の再読み込みでは差し替えません。

!!! warning "再開用の引数がディスクに残ります"
    `"ask"`・`"auto"`・関数にすると、アプリが報告した引数や作業フォルダーがユーザー専用の `%LOCALAPPDATA%\laztty\workspaces\v1\` に保存されます。引数にパスワードや API キーなどを含めるアプリを使う場合は、`"off"` のままにしてください。

!!! warning "auto はペインで動いたものをそのまま再実行します"
    ペインのシェルで実行したプログラムは、OSC 7577 で自分を再開候補として登録できます。`"auto"` にすると、正常に終了した後の再起動でそれを確認なしで実行します。信頼できるアプリだけを許したい場合は、関数で実行ファイルと引数を確かめてください。

対象は、昇格せずに同じ Windows ログオンで作成したローカル名前付きセッションのローカルペインです。SSH 共有セッション、SSH ペインでは無効です。`laztty`、`laztty -- PROGRAM`、新規ウィンドウ、`session new NAME` は作成時、`session recover NAME` は復旧時の設定を使います。`session attach` や設定の再読み込みでは変わりません。

管理者として実行しても設定を変更せずにセッションを作成し、稼働中のセッションに再接続できます。管理者権限ではワークスペースの保存とアプリの再開が無効です。保存済みセッションを一覧表示、復旧、破棄するには、通常権限で `session recover` を実行してください。

通常権限でもサーバーが保存先を開けなかった場合、新しいセッションでは保存とアプリの再開が無効になります。稼働中のセッションには再接続できます。復旧は保存先が利用できるまで停止し、保存済みの候補を残します。

- `"ask"` で復旧すると、候補のあるペインは保留になります。ペインを左クリックして、実行ファイル、引数、作業フォルダーを確認します。再開を選ぶと一度だけ実行します。キャンセルすると保留のまま残ります。通常シェルを選ぶと候補を破棄します。
- `"auto"`（と関数の `"auto"`）で確認を省くのは、次の条件をすべて満たす候補だけです。Windows の終了通知に応じて正常に保存できたこと、強制終了などで確認待ちの印が付いていないこと、所有者がペインのルートかシェルの直接の子であること、報告したプロセスの実行ファイルと今起動する実行ファイルが同じであること、作業フォルダーがあること、ネイティブの実行ファイルであること。満たさない候補は確認画面になります。
- `"off"` または設定を省略して復旧すると、保存済みの再開候補は失効し、通常のシェルで開きます。後から `"ask"` に戻しても、失効した候補は復活しません。

0.6 までの規則テーブル（`{ mode: "allowlist", rules: [...] }`）は廃止しました。設定エラーになるので、上の例のように関数で書き換えてください。

PowerShell または Nushell が再開の準備中なら、ペインに待ち時間の上限（20 秒）が表示されます。待っているペインをクリックすると、準備を中止して候補を残せます。手動で再開を選んだときは、そのウィンドウから取り消してください。

PowerShell では補助プロセスの終了を待つために .NET の `Process` を使います。組織のポリシーなどでこの呼び出しが制限されている場合、準備が時間切れになっても候補は残ります。アプリを再開せずに作業を続けるには、再度ペインを選んで通常シェルで開きます。

Neovim 連携が送る `nvim -S <保存ファイル>` のパスは起動ごとに変わります。関数で `p.argv` を確かめれば、このパスも許可できます。

ファイルが見つからない場合や、アプリが指定した作業フォルダーが消えている場合、再開ボタンは表示されません。通常シェルを選べます。アプリを起動する前に候補を消費するため、途中でサーバーが停止しても同じ候補を自動で繰り返し実行しません。

## 設定の反映時期 { #reload }

`laztty` で開いたウィンドウも、`session new`・`session attach`・`session recover` で開いたウィンドウも、起動時と設定ファイルの保存時に設定を読み込みます。複数のウィンドウで同じ端末を使う場合、見た目やキー割り当てはウィンドウごとに変えられます。

**セッションで共有する色とカーソルの設定**は、ローカルか SSH かを問わず、現在いちばん長く接続しているウィンドウから更新できます。たとえば先に開いた SSH ウィンドウが残っている間は、後から開いたローカルウィンドウで設定を保存しても、共有パレットは変わりません。先に開いたウィンドウで設定を再読み込みするか、それを閉じてから、残ったウィンドウのうち最も古い接続で再読み込みしてください。

`shell.program`・`shell.env`・`history`・`selection`・`images` は接続先の設定です。ホスト側のローカルウィンドウのうち最も古い接続から更新でき、SSH 側からは変更できません。

| 設定 | 反映される範囲とタイミング |
| --- | --- |
| `theme` の `foreground`・`background`・`palette`・`cursor`・`cursorText`・`cursorBorder`・`extended`、`cursor.style`・`cursor.blink` | セッションで共有。再読み込みとアプリモードの切り替えで既存の端末にも反映 |
| `shell.colorOutput` | セッションで共有し、新しいペインから |
| `shell.program`・`shell.env`・`history`・`selection`・`images.allowLocalMedia`・`images.storageMiB` | セッションで共有し、接続先の最も古いローカルウィンドウからの再読み込み後に作るペインから |
| 上記以外の `theme`、`cursor.blinkInterval`・`cursor.jumpTrail`、`font`、`window.decorations`・`window.backdrop`・`window.opacity`・`window.toggleOpacity`・`window.titleBar`・`window.motion`、`clipboard`、`mouse`、`sidebar` | 各ウィンドウの起動・再読み込み時 |
| `window.cols`・`window.rows`・`window.startMaximized` | ウィンドウの起動時のみ |
| `shell.resume` | 通常権限のローカルセッションの作成時・復旧時 |
| `shell.launchMenu`、キーマップ、`on()` のハンドラ | 各ウィンドウの起動・再読み込み時 |

再読み込みで設定エラーがあれば画面下端にエラーと行番号を表示し、修正するまで直前の設定を使います。設定ファイルを監視できない場合も起動できます。`action.reloadConfig()` を割り当てたキーで手動で読み直せます。再読み込みすると、ウィンドウのカーソル色への一時上書きは解除されます。

## 間違えたとき

設定に誤りがあると、画面下端にエラーと行番号が表示されます。端末は直前の設定で動き続けます。項目名の誤り、型の違い、範囲外の値、`null`、`#RRGGBB` でない色、方向の大文字、`config()`・`keymap.set()`・`keymap.del()`・`on()` を設定の評価後に呼んだ場合もエラーになります。項目の省略と `undefined` だけが未指定です。


## リンクを開く

端末側でクリックした HTTP(S) リンクとローカル文書の `file:///C:/...` URI は、既定で Windows の関連付けに従って開きます。マウス入力を要求するアプリ内では Shift を押しながらクリックします。OSC 8 のリンクと画面に書かれた URL の両方に対応します。

`openLink` を指定すると、確認済みのリンクをクリックした時だけ同期的に呼ばれます。例えばTXT ファイルだけを別のアプリで開きたい場合（任意の実行ファイル名に差し替え可能）:

```ts
import { config, exec } from "laztty";

config({
  openLink(link) {
    if (link.path?.toLowerCase().endsWith(".txt")) {
      void exec(["notepad.exe", link.path]);
      return "handled";
    }
    return "default";
  },
});
```

`link.url` はリンクの URL、`link.paneId` はクリック元のペイン ID、`link.path` は file URI の場合だけデコード済みの絶対パスです。ハンドラのない場合と `"default"` の場合だけ laztty が既定のアプリを開きます。`"handled"` または戻り値なしは既定動作を取り消します。例外、非同期ハンドラ、不正な戻り値で既定動作を行うことはありません。

- ファイルは固定ローカルドライブ上の実在する通常の文書/画像に限定します: PNG、JPEG、WebP、GIF、BMP、TIFF、PDF、TXT、MD、CSV、TEX、DOCX、XLSX、PPTX。実行ファイル、ショートカット、ネットワークパス、SUBST ドライブ、再解析点を経由するパスや代替データストリームは対象外です。`file://localhost/C:/...` も使えます。
- SSH 共有接続や laztty が管理する SSH ペインの file URI は開きません。通常のシェルから手動で実行した入れ子の SSH 接続は laztty が識別できないため、ホスト名なしまたは localhost の URI が手元のファイルを指す場合があります。意味を確認してからクリックしてください。
- 端末出力から直接実行されるコマンドではありません。ファイルシステムへの問い合わせもクリック後だけです。カスタムハンドラは設定を書いた利用者の権限で実行されます。信頼していないリンクをコマンド文字列に連結しないでください。
