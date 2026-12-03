# 設定で UI コンポーネントを書くアプリの調査

2026-12-04。設定例、拡張の読み込み、依存ライブラリとビルドの担当を一次資料で確認した。Zebar の Solid テンプレートは Windows でビルドした。

## 設定ファイルが UI のソースになる例

| アプリ | ユーザーが書くもの | 変換と描画の担当 |
| --- | --- | --- |
| Übersicht | ウィジェットディレクトリ内の `.jsx` に `command`、更新間隔、`render` などをエクスポートする。設定値と React の JSX が一つのファイルに並ぶ。 | アプリがフォルダーを監視し、Browserify と Babel で変換する。同梱の React/ReactDOM が描画する。独自の npm モジュールも利用できる。[利用例](https://tracesof.net/uebersicht/) · [変換の実装](https://github.com/felixhageloh/uebersicht/blob/master/server/src/bundleWidget.js) · [描画の実装](https://github.com/felixhageloh/uebersicht/blob/master/server/src/VirtualDomWidget.js) |
| AGS | `app.tsx` で `app.start({ ... })` と JSX を書き、タスクバーやボタンを組み立てる。部品は同じファイルにも別ファイルにも書ける。 | `ags run` が esbuild でバンドルし、GJS で実行する。AGS が解決する Gnim の JSX は GTK のウィジェットを生成する。[公式 TSX 例](https://aylur.github.io/ags/guide/first-widgets.html) · [起動](https://github.com/Aylur/ags/blob/main/cli/cmd/run.go) · [バンドル](https://github.com/Aylur/ags/blob/main/cli/lib/esbuild.go) |
| Quickshell | `shell.qml` に `PanelWindow` とその子要素を書く。Qt の `component` 構文で同じファイルに型を定義でき、別の QML ファイルにも分割できる。 | ホストの Qt/QML エンジンが読み込み、保存時にリロードする。[Quickshell 入門](https://quickshell.org/docs/v0.3.2/guide/introduction/) · [Qt の型定義](https://doc.qt.io/qt-6/qtqml-documents-definetypes.html) |
| Eww | `eww.yuck` に `defwidget` で引数付きの部品、`defwindow` で配置を書く。 | Eww が Yuck を解釈し、組み込み GTK ウィジェットで描く。[設定ガイド](https://elkowar.github.io/eww/configuration.html) |
| YASB（Windows） | リリース v2.0.9 は YAML で既存のウィジェット型と設定を選ぶ。開発中の `main` には、たとえば設定フォルダーの `widgets/CpuLoad/CpuLoad.qml` を書き、`config.yaml` のバーに `CpuLoad` を置く方式がある。 | 開発版は YASB 側の QML エンジンとデータ提供サービスを使う。[v2.0.9 のウィジェット実装](https://github.com/amnweb/yasb/blob/v2.0.9/src/core/widgets/yasb/custom.py) · [開発版での作成手順](https://github.com/amnweb/yasb/blob/main/docs/Writing-Widgets.md) |

設定と JSX を同じファイルに書く使い勝手に近いのは、Übersicht と AGS。両方とも設定者が書いた JSX の変換と、描画に使うライブラリをアプリ側で揃えている。Quickshell と Eww は同じ体験をそれぞれ QML と Yuck で実現している。

たとえば Übersicht では、設定フォルダーに置く `clock.jsx` に、取得コマンド・更新間隔・表示の部品を一緒に書ける。[ウィジェットの書き方](https://github.com/felixhageloh/uebersicht#writing-widgets)

```jsx
export const command = 'date +%H:%M'
export const refreshFrequency = 15_000
export const render = ({ output }) => <span>{output.trim()}</span>
```

## 設定から UI やプラグインを指定する例

| アプリ | 設定と部品の指定 | 描画・ビルドとホスト API |
| --- | --- | --- |
| Zebar（Windows では WebView2） | `zpack.json` の `widgets[].htmlPath` からウィジェットの HTML を指定する。ウィジェットごとにプロジェクトを用意できる。 | React のビルド不要テンプレートはブラウザー内の Babel で JSX を変換し、React と ReactDOM を CDN から読み込む。Solid テンプレートは `package.json` に `solid-js` を持ち、`vite-plugin-solid` を使って `dist` に出す。アプリは HTML をネイティブ WebView で開き、JS 側は `zebar` のデータ提供 API を使う。[設定例](https://github.com/glzr-io/zebar/blob/5f90d341867122175cb4a57af594a44752885056/resources/starter/zpack.json) · [React](https://github.com/glzr-io/zebar/blob/5f90d341867122175cb4a57af594a44752885056/resources/templates/widget-templates/react-buildless/index.html) · [Solid](https://github.com/glzr-io/zebar/tree/5f90d341867122175cb4a57af594a44752885056/resources/templates/widget-templates/solid-ts) · [読み込みの実装](https://github.com/glzr-io/zebar/blob/5f90d341867122175cb4a57af594a44752885056/packages/desktop/src/widget_factory.rs) |
| Hyper | 設定の `plugins` / `localPlugins` に登録する。プラグインの `decorateTab(Tab, env)` や `decorateTabs` がアプリの React コンポーネントをラップする。 | ホストが `env.React` を渡す。確認した実装では旧式の直接 `require('react')` に非推奨警告が付き、互換処理としてホストの React を返す。既存コンポーネントの props やライフサイクルも拡張 API の一部になる。[拡張 API](https://hyper.is/) · [実装](https://github.com/vercel/hyper/blob/canary/lib/utils/plugins.ts) |
| Zellij | KDL の `plugins` にある `tab-bar` エイリアスで標準バーを指定する。エイリアスの差し替え先としてローカルの `.wasm` も指定できる。 | 外部プラグインは Wasm をビルドして配る。ホストは `TabUpdate` の購読、タブ切り替え、描画場所を提供する。既存タブバーを置き換える構成の実例。[エイリアス](https://zellij.dev/documentation/tab-bar-alias.html) · [読み込み](https://zellij.dev/documentation/plugin-loading.html) · [イベント](https://zellij.dev/documentation/plugin-api-events) · [操作](https://zellij.dev/documentation/plugin-api-commands#switch_tab_to) |
| Tabby | プラグインパッケージの `package.json` に `tabby-plugin` を宣言し、Angular の `NgModule` を公開する。設定画面を追加する例では `SettingsTabProvider` と UI コンポーネントを登録する。 | webpack でプラグインをビルドし、Tabby が自身の Angular アプリに組み込む。Angular と Tabby の API はプラグインの peer dependencies に現れる。[開発ガイド](https://github.com/Eugeny/tabby/blob/master/HACKING.md) · [設定画面の実装](https://github.com/Eugeny/tabby/blob/master/tabby-plugin-manager/src/index.ts) · [依存関係](https://github.com/Eugeny/tabby/blob/master/tabby-plugin-manager/package.json) |
| Raycast | 拡張の `package.json` にコマンド名と `mode: "view"` を書き、対応する `src/<command>.tsx` から React コンポーネントをエクスポートする。 | `ray develop` / `ray build` が拡張を扱う。Raycast が `List` や `Form` といった React の要素をネイティブ UI に描く。[ファイル構成](https://developers.raycast.com/information/file-structure) · [UI API](https://developers.raycast.com/api-reference/user-interface) · [CLI](https://developers.raycast.com/information/developer-tools/cli) |
| VS Code | 拡張が Webview に HTML と JS を供給する。 | ホストは読み込みとメッセージ API を提供し、拡張側が Web UI を組み立てる。Web UI を作るライブラリをアプリの API から独立させる実装例。[Webview API](https://code.visualstudio.com/api/extension-guides/webview) |

Zebar のウィジェット設定に `"htmlPath": "./dist/index.html"` と書くと、コンポーネントは指定した HTML の側で起動する。Zellij では `tab-bar location="file:/home/me/my-tabs.wasm"` のように設定した先が既存のタブバーに入る。[Zebar の設定スキーマ](https://github.com/glzr-io/zebar/blob/5f90d341867122175cb4a57af594a44752885056/resources/zpack-schema.json) · [Zellij の読み込み](https://zellij.dev/documentation/plugin-loading.html)

### ターミナルやエディターが描画を引き受ける例

- WezTerm の Lua 設定は `format-tab-title` で文字列か色などを含む `FormatItem` の列を返せる。タブ枠、マウス操作、描画は WezTerm が担当する。[イベント仕様](https://wezterm.org/config/lua/window-events/format-tab-title.html)
- Neovim の lualine は `setup({ sections = ... })` に文字列を返す Lua 関数を直接渡せる。描画は Neovim のステータスラインで行う。[カスタムコンポーネント](https://github.com/nvim-lualine/lualine.nvim#custom-components)

## Zebar の Solid テンプレートの再現

コミット `5f90d341867122175cb4a57af594a44752885056` の公式テンプレートを取得し、`package.json.tera` の名前を埋めて Windows 上で `npm install --ignore-scripts --no-audit --no-fund --no-package-lock` と `npm run build` を実行した。ソースの TSX はそのまま使用した。解決した依存関係は Solid 1.9.2、`vite-plugin-solid` 2.8.2、Vite 5.0.11、`zebar` 3.3.1。42 モジュールを変換し、`dist/index.html`、相対パスで参照される JS と CSS を生成した。ここで確認したのは公式テンプレートのビルド工程。WebView2 上での表示や操作は別途実機確認が必要になる。[テンプレートのソース](https://github.com/glzr-io/zebar/tree/5f90d341867122175cb4a57af594a44752885056/resources/templates/widget-templates/solid-ts)

`npm run build -- --sourcemap` でもビルドし、HTML のスクリプトと CSS がローカルの `./assets/` を参照することを確認した。JS のソースマップには `solid-js/dist/solid.js`、`solid-js/web/dist/web.js`、`zebar/dist/index.js`、ウィジェットの `src/index.tsx` が含まれていた。

## laztty の設定設計への含意

現行の `laztty.ts` は QuickJS が起動と再読み込み時に評価する。モジュールとして公開するのは `laztty` と設定ディレクトリ内の相対 `.ts`。ステータスバーの設定は表示・色・幅を指定する。元の設計も、タブバーの表示・配置・スタイルを設定対象として挙げていた。[現在の設定](configuration.md) · [モジュール解決](../crates/laztty/src/config/runtime.rs)

| 目指す使い方 | laztty が提供するもの | UI を書く人が用意するもの |
| --- | --- | --- |
| ビルド済みのタブバーを設定で指定 | HTML/JS を開く WebView2 の領域と、型付きのタブ状態・操作 API | 依存を含めた UI のビルド成果物。配布済みのものを使う人はその成果物を指定する |
| 設定フォルダーに `.tsx` を書いて保存 | 上記に加え、UI プロジェクトをビルドして変更時に読み込み直す仕組み | コンポーネントのソースと、使うフレームワークを宣言する `package.json` など |
| 単一の設定ファイルに UI とキーマップを両方書く | JSX を扱う設定の評価・ビルド方式と UI の実行場所。AGS はこの形で専用の JSX ランタイムを提供している | 対応する JSX と API を使った設定ファイル |

「`import 'react'` と書ける」は、ビルドや実行の際に React の実体を解決できるという意味。Zebar の例では、実体は UI の npm 依存または CDN にある。Übersicht の例ではアプリが同梱する。ライブラリの入手先と JSX のビルドを誰が担当するかによって、タブバー作者の手順が変わる。

laztty では、設定からビルド済みのローカル HTML を指定する方式を採用する。TSX はタブバーのプロジェクトで監視ビルドできるようにし、laztty はビルド結果の更新でタブバーを再読み込みする。WebView2 の既存 API でローカル HTML/JS を読み込み、タブ一覧、選択中の ID、更新通知、開く・切り替える・閉じる操作をつなぐ。[ローカルコンテンツ](https://learn.microsoft.com/microsoft-edge/webview2/concepts/working-with-local-content) · [メッセージ交換のサンプル](https://learn.microsoft.com/en-us/microsoft-edge/webview2/samples/webview2apissample) · [laztty の設定案](architecture.md#カスタムタブバーの設定案)
