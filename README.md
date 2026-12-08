# laztty

laztty は、CLI・TUI が端末のセル領域に操作可能な HTML を表示できる、Windows 優先のネイティブターミナルを目指すプロジェクトです。たとえば Nushell のコマンドが出力の途中にグラフを置き、グラフをクリックすると、そのイベントがコマンドに戻ります。通常の文字出力、選択、シェルへの入力は端末が受け持ちます。

## 現在動くもの

各ペインの ConPTY 出力は Ghostty が処理します。文字、履歴、選択範囲、WebView の配置は同じ端末グリッドに基づきます。Rune と wgpu で描いた端末を WebView2 と合成します。タブと分割ペイン、全画面 TUI、背景透過、Windows 11 の Desktop Acrylic に対応しています。Acrylic 使用時は、外周とペイン間の余白に背後の色が透け、角丸のペイン面には端末の背景色が薄く重なります。分割すると既存のペインが縮みながら新しいペインが開き、閉じると残るペインがその場所へ広がります。

![laztty で Rust ファイルを編集中の Neovim](docs/images/neovim-rust.png)

## Windows で試す

Windows x64 では Scoop でインストールできます。bucket の追加は初回だけです。

```powershell
scoop bucket add laztty https://github.com/cotrin8672/laztty
scoop install laztty/laztty
laztty --help
```

更新は `scoop update` のあとに `scoop update laztty` を実行します。ZIP で使う場合は `laztty-windows-x64.zip` を展開し、`laztty.exe` を起動します。[最新の GitHub Release](https://github.com/cotrin8672/laztty/releases/latest)

ソースからのビルドには Rust stable の MSVC ツールチェーン、Visual Studio Build Tools の「C++ によるデスクトップ開発」、Windows SDK、Git、PATH 上の Zig 0.17.1 が必要です。実行確認環境は Windows 11 x64 のデスクトップです。[ビルドに必要なツール](docs/build.md#必要なツール) · [Rust のセットアップ](https://rustup.rs/)

リポジトリのルートから、Microsoft の ConPTY を同梱した日常利用向けのビルドを作れます。スクリプトが最後に表示する `laztty.exe` を起動します。引数なしでは Nushell、UDEV Gothic 35NFLG 11 pt、Cyberdream 配色、Acrylic、最大化で開きます。配布ディレクトリには CLI 用の `laztty-view.exe`、同一バージョンの `conpty.dll` と `OpenConsole.exe`、LuaLS の型宣言 `types/laztty.lua` が入ります。[Microsoft の ConPTY パッケージ](https://www.nuget.org/packages/Microsoft.Windows.Console.ConPTY/1.25.261109001)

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

通常起動では `%USERPROFILE%\.config\laztty\laztty.lua` を読みます。ファイルがなければ組み込み設定を使います。[Lua 設定ガイド](guide/docs/config/index.md)

下部のステータスバーを左ドラッグするとウィンドウを移動できます。縁をドラッグするとサイズ変更、本文を Ctrl+Shift+左ドラッグすると移動できます。本文で Alt+左ドラッグすると、表やログから矩形範囲を選択できます。マウスボタンを離すと選択した文字をコピーします。通常起動時に Windows が Acrylic を提供できない場合は、不透明な背景でシェルを開きます。

通常画面の履歴では、ポインター下のペインを縦ホイール 1 目盛りにつき 3 行、約 120 ms かけてスクロールします。端数の目盛りやピクセル単位の入力は、その移動量をすぐに反映します。出力行に結び付いた画像と WebView も文字と一緒に動きます。[スクロールの検証](docs/validation.md#ホイールの時間補間)

ドラッグで範囲、ダブルクリックで単語、トリプルクリックで論理行を選択します。キーボードでタブやペインを操作するには [Lua のキーマップ](guide/docs/config/keys.md) を設定します。

エクスプローラーからファイルやフォルダーをドロップすると、編集中の行にパスを挿入します。複数選択にも対応し、続けて引数を入力できます。パスの引用形式は起動したシェルに合わせます。Neovim などの代替画面では Windows 形式を使います。

出力やスクロール履歴の HTTP・HTTPS リンクは、ポインターを重ねて左クリックすると既定のブラウザーで開きます。画面端で折り返した URL と、CLI が OSC 8 で設定した表示名付きリンクに対応します。リンク上をドラッグすると文字を選択できます。

OSC 133 を送るシェルでは、出力を Ctrl+Alt+左クリックするとコマンドの出力全体をコピーできます。終了コードを受け取ると、コマンドの行頭に成功・失敗の印が付きます。[シェル統合の設定](guide/docs/config/index.md#シェル統合)

### SSH プロファイルで開く

```powershell
laztty --ssh devbox
laztty session new dev --ssh devbox
```

`devbox` は OpenSSH の `Host` 名です。Windows の OpenSSH クライアントが `%USERPROFILE%\.ssh\config` を読み、接続先、認証、踏み台などを決めます。タブに alias が表示され、ペインを分割すると同じ alias で新しい SSH シェルが開きます。新しいシェルの作業場所は通常の SSH ログインどおりです。[Windows の OpenSSH 設定](https://learn.microsoft.com/en-us/windows-server/administration/openssh/openssh-server-configuration)

設定でキーから開くには [SSH プロファイルのキーマップ](guide/docs/config/keys.md#ssh-プロファイルを開く)を使えます。SSH オプションやリモートコマンドを渡す場合は、通常のプログラム起動として `laztty -- ssh -v devbox` のように実行できます。

### GUI を閉じても端末を残す

名前付きセッションでは、同じ Windows ログオンの独立した laztty プロセスが mux、ConPTY、端末の画面と履歴を所有します。たとえば `work` で Neovim を使っている途中でウィンドウを閉じても、同じビルドから次のように戻れます。

```powershell
laztty session new work -- nvim
# ウィンドウを閉じた後、別のシェルから実行
laztty session list
laztty session attach work
```

`session list` は生きている名前を JSON 配列で表示します。別の GUI から同じ名前に attach することもできます。同じペインを開いていても、各 GUI は独立して履歴をスクロールできます。ペインが OSC 52 で送ったテキストは、そのペインを選択してフォーカスしている GUI のクリップボードに届きます。

キーマップや GUI の接続なしでも、別のシェルからペインを調べ、分割やタブ作成ができます。

```powershell
laztty session panes work
laztty session split work --pane-id 0 --right
laztty session new-tab work -- nvim
```

`panes` はタブとペインの ID、作業ディレクトリ、プログラム、セル位置を JSON で返します。`split` と `new-tab` は `--cwd` と `-- PROGRAM ARG...` を受け取り、作ったタブとペインの ID を返します。コマンドを省略するとセッションの既定プログラムを起動します。作業ディレクトリを省略すると分割は元ペイン、タブ作成はセッションの開始時のディレクトリを使います。

[smart-splits.nvim との連携](integrations/neovim/README.md)では、Neovim の起動時に開いた接続を使って、フォーカス移動とサイズ変更をサーバーに送ります。

最初の GUI が端末サイズを決めます。別のウィンドウにサイズを合わせるには `laztty session attach work --take-size` を使います。個々のペインやタブを明示的に閉じるとその子は終了します。セッション内の全プログラムを終了するには `laztty session close work` を使います。サーバープロセスの停止や Windows の再起動でセッションは終了します。

### 別の Windows PC から名前付きセッションに接続する

セッションを動かす Windows PC で共有を指定します。

```powershell
laztty session new work --ssh-share
```

手元の Windows PC から、OpenSSH で接続できるホスト名または SSH 設定のエイリアスを指定します。

```powershell
laztty session list --ssh desktop-home
laztty session attach work --ssh desktop-home --take-size
```

手元の OpenSSH クライアントには確認済みのホスト鍵と非対話で使える認証を設定してください。接続先では Windows OpenSSH Server のコマンド実行環境から、セッションを作った版と同じ `laztty.exe` を PATH で起動できる必要があります。接続先のデスクトップと SSH では同じ Windows ユーザーと同じ整合性レベルを使います。手元の laztty は同じプロトコル版に対応していれば接続できます。[Windows OpenSSH の設定](https://learn.microsoft.com/en-us/windows-server/administration/openssh/openssh-server-configuration)

手元の GUI を閉じても接続先の端末は動き続けます。セッションを作ったログオンからは、`laztty session attach work --ssh-share` で開き、`laztty session close work --ssh-share` で終了できます。共有セッションのローカル一覧は `laztty session list --ssh-share` で確認できます。

名前付きセッションの GUI はキー入力、貼り付け、マウス入力、タブ、ペイン分割に対応します。履歴検索、選択コピー、コマンドパレット、ペイン内 WebView が必要なときは通常起動の `laztty` を使ってください。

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

### Kitty Text Sizing

ConPTY 同梱版では OSC 66 の文字サイズと幅の指定が使えます。ペイン内で PowerShell の次の行を実行すると、`Hello` が 2 倍の高さで表示されます。

```powershell
[Console]::Write("`e]66;s=2;Hello`a`r`n`r`n")
```

明示幅、分数倍率と位置合わせ、部分描画に対応しています。`w=0` の文字幅は Ghostty の Unicode テーブルに従います。画面を縮めて複数行の文字が途中で分断される場合は、その文字を消去します。対応確認には、プログラムからのカーソル位置照会（CPR）を使えます。[Kitty Text Sizing の仕様](https://sw.kovidgoyal.net/kitty/text-sizing-protocol/)

### WebView と画像を試す

ConPTY 同梱の配布フォルダーで次を実行すると、組み込みのプロファイルで確認用ウィンドウが開きます。

```powershell
.\laztty.exe test
```

赤・緑・青の画像と、WebView2 の入力フォームが表示されます。フォームに文字を入力して **Verify** を押すと、ページに `Verified:` と入力した値が表示されます。**Close** でフォームを閉じ、端末側にフォーカスを戻して Enter を押すと終了します。ウィンドウを直接閉じることもできます。

`test webview` と `test kgp` で表示するデモを選べます。起動済みの laztty ペインで `laztty test --here` を実行すると、その出力位置に表示されます。同梱の `laztty-view.exe` は `laztty.exe` と同じフォルダーに置き、フォームの表示には WebView2 Runtime を使います。

### エクスプローラーから対応 TUI にファイルを渡す（OSC 72）

ConPTY 同梱版では、ローカルファイルをドロップ先のペインにドラッグできます。kitty のドロッププロトコルに対応した TUI がコピーを受諾すると、ドロップ後に `text/uri-list` としてファイルの URI を取得できます。通常のシェルでは従来どおりパスを入力します。[kitty の仕様](https://sw.kovidgoyal.net/kitty/dnd-protocol/)

### 進捗を表示する（OSC 9;4）

対応する CLI の進捗はタブに表示され、アクティブなペインの進捗は Windows のタスクバーにも反映されます。PowerShell から次のように表示と消去を試せます。

```powershell
[Console]::Write("`e]9;4;1;40`a")
[Console]::Write("`e]9;4;0`a")
```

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
| [laztty ドキュメント（GitHub Pages）](https://cotrin8672.github.io/laztty/) | [ガイドのソース](guide/docs/index.md)。 設定例・キー・色・LuaLS 型定義。プレビューは `cd guide` の後に `uvx --from zensical==0.1.5 zensical serve`。同じコマンドの `serve` を `build` に替えると `guide/site/` に静的サイトを生成します。 |
| [GPU・グリフの検査](docs/glyph-audit.md) | 使用アダプター、2 書体の収録文字のピクセル検査、絵文字とフォールバック |
| [端末描画](docs/rendering.md) | Rune の描画経路と過去の実機比較 |
| [VT エンジン](docs/vt-engines.md) | Ghostty への移行と端末コアの測定 |
| [Surface プロトコル](docs/protocol.md) | HTML の登録、APC とソケットでの配置、フォームの JSON 応答 |
| [Kitty Graphics Protocol](docs/kitty-graphics.md) | ConPTY 同梱版で画像を表示する例、転送媒体、描画順と検証結果 |
| [今後の検証項目](docs/roadmap.md) | Kitty Graphics Protocol の転送媒体とスクロール時の描画計測 |

設計の起点は [「枝分かれ · CLIとGUIの統合 envision」](https://chatgpt.com/c/6b105c0d-15c8-83ee-b045-eaf468afafd7) です。
