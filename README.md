# laztty

laztty は、CLI・TUI が端末のセル領域に操作可能な HTML を表示できる、Windows 優先のネイティブターミナルを目指すプロジェクトです。たとえば Nushell のコマンドが出力の途中にグラフを置き、グラフをクリックすると、そのイベントがコマンドに戻ります。通常の文字出力、選択、シェルへの入力は端末が受け持ちます。

## 現在動くもの

各ペインの ConPTY 出力は Ghostty が処理します。文字、履歴、選択範囲、WebView の配置は同じ端末グリッドに基づきます。Sugarloaf と wgpu で描いた端末を WebView2 と合成します。タブと分割ペイン、全画面 TUI、背景透過、Windows 11 の Desktop Acrylic に対応しています。

![laztty で Rust ファイルを編集中の Neovim](docs/images/neovim-rust.png)

## Windows で試す

初回の GitHub Release は Ghostty 統合後に予定しています。公開後は Windows x64 で次のコマンドを使えます。Scoop が ZIP の SHA-256 を確認してインストールします。

```powershell
scoop install https://github.com/cotrin8672/laztty/releases/latest/download/laztty.json
laztty --help
```

公開前のビルドは、成功した Windows workflow の `windows-x64` artifact から ZIP を取得し、展開して起動できます。

ソースからのビルドには Rust stable の MSVC ツールチェーン、Visual Studio Build Tools の「C++ によるデスクトップ開発」、Windows SDK、Git、PATH 上の Zig 0.17.1 が必要です。実行確認環境は Windows 11 x64 のデスクトップです。[ビルドに必要なツール](docs/build.md#必要なツール) · [Rust のセットアップ](https://rustup.rs/)

リポジトリのルートから、Microsoft の ConPTY を同梱した日常利用向けのビルドを作れます。スクリプトが最後に表示する `laztty.exe` を起動します。引数なしでは Nushell、UDEV Gothic 35NFLG 11 pt、Cyberdream 配色、Acrylic、最大化で開きます。配布ディレクトリには CLI 用の `laztty-view.exe`、同一バージョンの `conpty.dll` と `OpenConsole.exe`、設定の型宣言 `laztty.d.ts` が入ります。[Microsoft の ConPTY パッケージ](https://www.nuget.org/packages/Microsoft.Windows.Console.ConPTY/1.25.261109001)

```powershell
uv run --script tools/build_windows.py
.\target\windows-x64\daily\laztty.exe
```

開発中は Windows 標準の ConPTY を使って直接起動することもできます。

```powershell
cargo run --locked --release -- nu
cargo run --locked --release -- --background acrylic --opacity 0.55 -- pwsh
cargo run --locked --release -- --background transparent --opacity 0.75 -- nvim --clean
```

通常起動は `%USERPROFILE%\.config\laztty\laztty.ts` を読みます。設定ファイルがないときは [同梱の TypeScript プロファイル](examples/laztty.ts) を使い、Nushell を検出できない場合は `COMSPEC`（通常は `cmd.exe`）を起動します。設定を実行する JavaScript エンジンは `laztty.exe` に含まれます。`--no-config` は標準の配色・不透明背景・COMSPEC を使う最小構成です。`--opacity` は背景の不透明度で、0 は透明、1 は不透明です。文字、カーソル、アプリが明示したセル背景の色を保ちます。Acrylic は Windows 11 build 22621 以降で Windows の「透明効果」を有効にして使います。

下部のステータスバーを左ドラッグするとウィンドウを移動できます。縁をドラッグするとサイズ変更、本文を Ctrl+Shift+左ドラッグすると移動、Alt+F4 で終了します。本文で Alt+左ドラッグすると、表やログから矩形範囲を選択できます。マウスボタンを離すと選択した文字をコピーします。通常起動時に Windows が Acrylic を提供できない場合は、不透明な背景でシェルを開きます。

通常画面の履歴では、ポインター下のペインを縦ホイール 1 目盛りにつき 3 行スクロールします。連続して回すと移動中の速さを引き継ぎ、逆に回すとその位置から折り返します。端数の目盛りやピクセル単位の入力はすぐに反映します。出力行に結び付いた画像と WebView も文字と一緒に動きます。Shift+PageUp / PageDown ではページ単位に移動します。[スクロールの検証](docs/validation.md#ホイールの時間補間)

ドラッグで範囲、ダブルクリックで単語、トリプルクリックで論理行を選択します。Ctrl+C は選択があればコピーし、なければ実行中のコマンドへ割り込みを送ります。Ctrl+V で貼り付け、Ctrl+プラス・マイナスで文字サイズ変更、Ctrl+0 でリセット、Ctrl+Shift+B で背景ぼかし、Ctrl+Shift+N で全画面を切り替えます。

OSC 133 を送るシェルでは、Ctrl+Shift+PageUp / PageDown で履歴の前後のプロンプトに移動できます。コマンドの出力を Ctrl+Alt+左クリックすると、そのコマンドの出力全体をコピーします。名前付きセッションでも同じ操作を使えます。[ペイン変数と TypeScript 設定](docs/configuration.md#ペイン変数osc-1337)

キーボードで過去の出力をコピーするときは Ctrl+Shift+X で履歴を開き、矢印で移動します。`v` で文字、Shift+V で行、Ctrl+V で矩形を選択し、`y` でコピーして元の入力に戻ります。

エクスプローラーからファイルやフォルダーをドロップすると、編集中の行にパスを挿入します。複数選択にも対応し、続けて引数を入力できます。パスの引用形式は起動したシェルに合わせます。Neovim などの代替画面では Windows 形式を使います。

親環境の `TERM=dumb` と `NO_COLOR=1` を引き継いで起動した場合も、既定では子シェルの `NO_COLOR` を取り除き、CLI が端末向けの色を使えるようにします。`opt.color_output` でこの動作を選べます。[TypeScript 設定](docs/configuration.md)

Ctrl+Shift+F で画面とスクロール履歴を検索します。単語を選択して開くとその語で検索し、選択がなければ前回の検索を再開します。Enter / Ctrl+P で古い一致へ、Ctrl+N で新しい一致へ移動します。Esc を押すと見つけた行をそのまま読めます。文字を入力するとプロンプトへ戻ります。Ctrl+Shift+K で、現在の画面と入力途中のコマンドを保ったままスクロール履歴を消去します。

出力やスクロール履歴の HTTP・HTTPS リンクは、ポインターを重ねて左クリックすると既定のブラウザーで開きます。画面端で折り返した URL と、CLI が OSC 8 で設定した表示名付きリンクに対応します。リンク上をドラッグすると文字を選択できます。

Ctrl+Shift+T で同じウィンドウに新しいタブを開きます。新しいシェルは選択中のペインの作業フォルダーで起動し、すぐに入力できます。元のタブに戻ると入力途中のコマンドを続けられます。シェルが作業場所を通知しない場合は起動時のフォルダーを使います。Ctrl+Q を離してから h/j/k/l を押すと左・下・上・右にペインを分割し、Alt+h/j/k/l で移動します。

### GUI を閉じても端末を残す

名前付きセッションでは、同じ Windows ログオンの独立した laztty プロセスが mux、ConPTY、端末の画面と履歴を所有します。たとえば `work` で Neovim を使っている途中でウィンドウを閉じても、同じビルドから次のように戻れます。

```powershell
laztty session new work -- nvim
# ウィンドウを閉じた後、別のシェルから実行
laztty session list
laztty session attach work
```

`session list` は生きている名前を JSON 配列で表示します。別の GUI から同じ名前に attach することもできます。最初の GUI が端末サイズを決めます。別のウィンドウにサイズを合わせるには `laztty session attach work --take-size` を使います。個々のペインやタブを明示的に閉じるとその子は終了します。セッション内の全プログラムを終了するには `laztty session close work` を使います。サーバープロセスの停止や Windows の再起動でセッションは終了します。

名前付きセッションの GUI はキー入力、貼り付け、マウス入力、タブ、ペイン分割に対応します。複数の GUI で同じペインを見るとスクロール位置を共有します。履歴検索、選択コピー、コマンドパレット、ペイン内 WebView が必要なときは通常起動の `laztty` を使ってください。

### ローカル HTML をグリッドに表示

TypeScript 設定の `opt.webview` で、ビルド済みのローカル HTML をペイン内のセル矩形に表示できます。WebView2 Evergreen Runtime が必要です。[WebView2 Runtime の配布](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution)

上の手順でビルドしたあと、リポジトリのルートから次を実行します。

```powershell
.\target\windows-x64\daily\laztty.exe --config-file .\examples\webview-grid.ts -- `
  powershell.exe -NoLogo -NoProfile -NoExit -Command "1..8 | ForEach-Object { Write-Host }; Write-Host 'ConPTY output'"
```

ペインの左上 32 列 × 8 行に日本語入力欄のある HTML が開き、その下に `ConPTY output` と PowerShell のプロンプトが表示されます。

1. HTML の「日本語入力」欄をクリックし、Windows の日本語 IME をオンにします。
2. 「にほん」と入力し、スペースで変換して候補から「日本」を選び、Enter で確定します。
3. HTML の下にある PowerShell のプロンプトをクリックし、英数入力で `echo OK` を実行します。プロンプトに `OK` が表示されます。

`html` の相対パスは、`--config-file` で選んだ設定ファイルのあるフォルダーが基準です。絶対パスも指定できます。[設定例](examples/webview-grid.ts) · [HTML](examples/webview-grid.html)

### CLI からフォームを開いて JSON を受け取る

リポジトリのルートで開いた laztty 内のシェルから次を実行します。コマンドの出力位置に 36 列 × 8 行のフォームが開き、端末の出力と一緒にスクロールします。フォームが開いている間は、その行まで履歴を戻すと再表示されます。

```powershell
.\target\windows-x64\daily\laztty-view.exe --cols 36 --rows 8 .\examples\webview-form.html
```

「日本語テキスト」をクリックし、Windows の日本語 IME で「にほん」を「日本」に変換して Enter で確定します。「送信」をクリックするとフォームが閉じ、コマンドは UTF-8 の JSON を標準出力に 1 行書き、同じペインのシェルに戻ります。

```json
{"text":"日本"}
```

HTML の相対パスは、コマンドを実行したシェルの作業フォルダーが基準です。配布フォルダーが PATH にある場合は、同じ引数で `laztty-view` を実行できます。[フォームのソース](examples/webview-form.html) · [コマンドの仕様](docs/protocol.md#laztty-view-のフォーム往復)

### APC とソケットで HTML を配置する

リポジトリのルートでペイン内向けのサンプルをビルドします。

```powershell
cargo build --locked --release -p laztty-surface --example webview_protocol
```

laztty のペインからリポジトリのルートで、次のどちらかを実行します。ソケットは Windows 標準の ConPTY でも使えます。APC は上の Windows ビルド手順で作った、ConPTY 1.25.261109001 同梱版で試せます。

```powershell
.\target\release\examples\webview_protocol.exe socket
.\target\release\examples\webview_protocol.exe apc
```

Enter を押すと日本語入力欄のある HTML が表示されます。入力欄に文字を書き、上端の案内行をクリックして Enter を押すと、入力値を保ったまま HTML が移動し、表示領域が広がります。次の Enter で表示を解除し、もう一度押すとシェルへ戻ります。途中で終了するときは案内行をクリックして Ctrl+C を押します。[サンプルのソース](crates/surface-ipc/examples/webview_protocol.rs) · [配置の仕様](docs/protocol.md#webview-の登録と配置)

### WebView と画像を試す

ConPTY 同梱の配布フォルダーで次を実行すると、組み込みのプロファイルで確認用ウィンドウが開きます。

```powershell
.\laztty.exe test
```

赤・緑・青の画像と、WebView2 の入力フォームが表示されます。フォームに文字を入力して **Verify** を押すと、ページに `Verified:` と入力した値が表示されます。**Close** でフォームを閉じ、端末側にフォーカスを戻して Enter を押すと終了します。ウィンドウを直接閉じることもできます。

`test webview` と `test kgp` で表示するデモを選べます。起動済みの laztty ペインで `laztty test --here` を実行すると、その出力位置に表示されます。同梱の `laztty-view.exe` は `laztty.exe` と同じフォルダーに置き、フォームの表示には WebView2 Runtime を使います。

### エクスプローラーから対応 TUI にファイルを渡す（OSC 72）

ConPTY 同梱版では、ローカルファイルをドロップ先のペインにドラッグできます。kitty のドロッププロトコルに対応した TUI がコピーを受諾すると、ドロップ後に `text/uri-list` としてファイルの URI を取得できます。通常のシェルでは従来どおりパスを入力します。[kitty の仕様](https://sw.kovidgoyal.net/kitty/dnd-protocol/)

### プログラムの状態を表示する（OSC 7501）

ペイン内のプログラムは、進行状況や承認待ちをウィンドウタイトルとタブに表示できます。たとえば PowerShell で次の 2 行を順番に実行すると、完了したビルドの表示を確認してから消せます。

```powershell
[Console]::Write("$([char]27)]7501;state=done:id=build:app=build$([char]7)")
[Console]::Write("$([char]27)]7501;state=clear:id=build$([char]7)")
```

子タスクは `id=build/test` のようなパスで個別に更新できます。`working` と `blocked` の表示は次のシェルプロンプト（OSC 133 A）で消え、`done` と `error` は残ります。対応状況を `OSC 7501 ; ? ST` で問い合わせるプログラムには、応答を受信できる ConPTY 同梱版を使ってください。[Program Status Protocol](https://www.superlogical.com/rex/docs/build/program-status)

## 開発と検証

```powershell
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

実ウィンドウを操作する検証は [Windows 互換性・性能測定](docs/validation.md)、開発ビルドの設定と実測は [開発ビルド](docs/build.md) にまとめました。

## 設計資料

| 資料 | 内容 |
| --- | --- |
| [アーキテクチャ](docs/architecture.md) | 端末・WebView の合成、入力と座標、設定 |
| [TypeScript 設定](docs/configuration.md) | フォント、配色、キー、Acrylic、ステータスバー、ホットリロード。[設定例](examples/laztty.ts) |
| [GPU・グリフの検査](docs/glyph-audit.md) | 使用アダプター、2 書体の収録文字のピクセル検査、絵文字とフォールバック |
| [端末描画](docs/rendering.md) | 現在の Sugarloaf 描画と過去の実機比較 |
| [VT エンジン](docs/vt-engines.md) | Ghostty への移行と端末コアの測定 |
| [Surface プロトコル](docs/protocol.md) | HTML の登録、APC とソケットでの配置、フォームの JSON 応答 |
| [Kitty Graphics Protocol](docs/kitty-graphics.md) | ConPTY 同梱版で画像を表示する例、転送媒体、描画順と検証結果 |
| [今後の検証項目](docs/roadmap.md) | Kitty Graphics Protocol の転送媒体とスクロール時の描画計測 |

設計の起点は [「枝分かれ · CLIとGUIの統合 envision」](https://chatgpt.com/c/6b105c0d-15c8-83ee-b045-eaf468afafd7) です。
