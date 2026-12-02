# laztty

laztty は、CLI・TUI が端末のセル領域に操作可能な HTML を表示できる、Windows 優先のネイティブターミナルを目指すプロジェクトです。たとえば Nushell のコマンドが出力の途中にグラフを置き、グラフをクリックすると、そのイベントがコマンドに戻ります。通常の文字出力、選択、シェルへの入力は端末が受け持ちます。

## 現在動くもの

Windows 用の単一ペイン端末が動きます。ConPTY に接続したシェルの入出力を Alacritty の VT エンジンで処理し、DirectWrite・Direct2D・DirectComposition で表示します。マウス選択、コピー・貼り付け、スクロール履歴、全画面 TUI、背景透過、Windows 11 の Desktop Acrylic に対応しています。通常起動時に WebView2 は読み込みません。

![laztty で Rust ファイルを編集中の Neovim](docs/images/neovim-rust.png)

## Windows で試す

開発には Rust stable の MSVC ツールチェーン、Visual Studio Build Tools の「C++ によるデスクトップ開発」と Windows SDK を使います。実行確認環境は Windows 11 x64 のデスクトップです。[Rust のセットアップ](https://rustup.rs/)

リポジトリのルートから実行します。

```powershell
cargo run --locked --release -- nu
cargo run --locked --release -- --background acrylic --opacity 0.55 -- pwsh
cargo run --locked --release -- --background transparent --opacity 0.75 -- nvim --clean
```

コマンドを省略すると `COMSPEC`（通常は `cmd.exe`）を起動します。2 回目以降は `.\target\release\laztty.exe` を直接起動できます。`--opacity` は背景の不透明度で、0 は透明、1 は不透明です。文字、カーソル、アプリが明示したセル背景の色を保ちます。Acrylic は Windows 11 build 22621 以降で Windows の「透明効果」を有効にして使います。

たとえば WezTerm で UDEV Gothic を 11 pt、タイトルバーなし、Acrylic で使っている場合は次の指定で起動できます。サイズ変更はウィンドウの縁、移動は Alt+左ドラッグ、終了は Alt+F4 です。

```powershell
.\target\release\laztty.exe --font "UDEV Gothic 35NFLG" --font-size 11 --decorations resize --background acrylic --opacity 0 -- nu
```

ホイールで履歴をスクロールし、Shift+PageUp / PageDown でページ単位に移動します。マウスドラッグで選択し、Ctrl+Shift+C でコピー、Ctrl+Shift+V または Shift+Insert で貼り付けます。

親環境の `TERM=dumb` と `NO_COLOR=1` を引き継いで起動した場合も、既定では子シェルの `NO_COLOR` を取り除き、CLI が端末向けの色を使えるようにします。Lua の `color_output` でこの動作を選べます。[Lua 設定](docs/configuration.md)

## 開発と検証

```powershell
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

実ウィンドウを操作する検証は [Windows 互換性・性能測定](docs/validation.md)、開発ビルドの設定と実測は [開発ビルド](docs/build.md) にまとめました。

WebView2 の検証は別バイナリです。`cargo run --locked -p composition-probe` で非表示 HWND の Visual に WebView2 を接続し、ページから返るメッセージを確認できます。これには Evergreen Runtime が必要で、プロファイルは `%LOCALAPPDATA%\laztty\composition-probe` に作成されます。[WebView2 Runtime の配布](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution)

## 設計資料

| 資料 | 内容 |
| --- | --- |
| [アーキテクチャ](docs/architecture.md) | 端末・WebView・合成の責務、入力、Lua、技術選定の状態 |
| [Lua 設定](docs/configuration.md) | フォント、配色、キー、Acrylic、ホットリロード。[設定例](examples/laztty.lua) |
| [GPU・グリフの検査](docs/glyph-audit.md) | 使用アダプター、2 書体の収録文字のピクセル検査、絵文字とフォールバック |
| [描画方式の比較](docs/rendering.md) | DirectWrite・Direct2D と Sugarloaf の実機試験、グリフの確認 |
| [Surface プロトコル草案](docs/protocol.md) | CLI が HTML を登録し、セルに配置してイベントを受け取るまで |
| [実装計画と検証項目](docs/roadmap.md) | 最初の可視プロトタイプ、実機での合格条件、端末 MVP への順序 |

設計の起点は [「枝分かれ · CLIとGUIの統合 envision」](https://chatgpt.com/c/6b105c0d-15c8-83ee-b045-eaf468afafd7) です。
