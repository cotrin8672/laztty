# laztty

<img align="right" width="88" src="crates/laztty/assets/laztty.svg" alt="laztty Night Blue アイコン">

laztty は、端末の出力に HTML フォームやグラフを置ける Windows ターミナルです。フォームは文字と一緒にスクロールし、`laztty view` で開いたフォームの回答は JSON でシェルに戻ります。タブとペインの配置は名前付きセッションに残せます。

![laztty v0.1.0 で HTML フォームを表示し、ペインを開閉してから送信結果を JSON で受け取る](docs/images/laztty-webview-demo.gif)

[実機デモの MP4](docs/images/laztty-webview-demo.mp4) · [最新リリース](https://github.com/cotrin8672/laztty/releases/latest) · [ガイド](https://cotrin8672.github.io/laztty/) · [品質レポート](https://cotrin8672.github.io/laztty/quality/)

## インストール

Windows x64 では Scoop でインストールできます。bucket の追加は初回だけです。

```powershell
scoop bucket add laztty https://github.com/cotrin8672/laztty
scoop install laztty/laztty
laztty -- powershell.exe
```

組み込み設定では `nu` を使い、見つからない場合は `%COMSPEC%` で起動します。更新は `scoop update` のあとに `scoop update laztty` を実行します。ZIP で使う場合は `laztty-windows-x64.zip` を展開して、配布フォルダーから `laztty.exe` を起動します。[最新リリース](https://github.com/cotrin8672/laztty/releases/latest)

| やりたいこと | 最初の一手 |
| --- | --- |
| WebView や画像を表示する | `laztty test webview` または `laztty test kgp`。[フォームの回答を受け取る](#cli-からフォームを開いて-json-を受け取る) |
| 作業中の端末に戻る | `laztty session list` で名前を調べ、[実行中のセッションに再接続](#gui-を閉じても端末を残す) |
| フォントや分割キーを変える | [小さな Lua 設定で試す](https://cotrin8672.github.io/laztty/config/#first-config)。[設定項目](guide/docs/config/reference.md)と[アクション](guide/docs/config/actions.md)から引くこともできます。 |
| アプリから WebView を使う | [配布版の登録・配置とフォーム](docs/protocol.md) ／ [Orzma v2 の APC・仮想配置（開発プレビュー）](guide/docs/protocol/orzma-v2.md) |

## ペイン内 WebView を試す

WebView の表示には WebView2 Runtime が必要です。

配布版には WebView と画像のデモがあります。

```powershell
laztty test webview
laztty test kgp
```

WebView のデモでは HTML フォームに入力し、**Verify** で入力値を確認できます。**Close** でフォームを閉じ、端末にフォーカスを戻して Enter を押すと終了します。`laztty test` はフォームと画像を一緒に表示します。起動済みの laztty 内から `laztty test --here` を実行すると、その出力位置に表示します。

### CLI からフォームを開いて JSON を受け取る

laztty 内のシェルで、このリポジトリのルートから実行します。コマンドの出力位置に 36 列 × 8 行の HTML フォームが開きます。

```powershell
$answer = laztty view --cols 36 --rows 8 .\examples\webview-form.html | ConvertFrom-Json
$answer.text
```

「日本語テキスト」に `日本` と入力して「送信」を押すと、フォームが閉じ、同じペインのシェルにフォーカスが戻ります。`$answer.text` の値は `日本` です。`laztty view` は最初の回答だけを UTF-8 の JSON 1 行で標準出力へ返します。

```json
{"text":"日本"}
```

開いているフォームは出力行と一緒にスクロールし、履歴を戻すと同じ行に再表示されます。HTML の相対パスはシェルの作業フォルダーが基準です。[フォームのソース](examples/webview-form.html) · [WebView の仕様](docs/protocol.md#laztty-view-のフォーム往復)

旧版のスクリプトでは `laztty-view` を `laztty view` に変更してください。HTML では `window.chrome.webview.postMessage(value)` を `window.orzma.emit("submit", value)` に置き換えます。既定のサイズは 40 列 × 8 行で、1〜400 列、1〜200 行を指定できます。

### APC とソケットで HTML を配置する

<details>
<summary>開発者向け：登録済み HTML の配置をサンプルで試す</summary>

リポジトリのルートでペイン内向けのサンプルをビルドします。

```powershell
cargo build --locked --release -p laztty-surface --example webview_protocol
```

laztty のペインからリポジトリのルートで、次のどちらかを実行します。ソケットは Windows 標準の ConPTY でも使えます。APC は ConPTY 1.25.261109001 を同梱した配布版と開発ビルドで試せます。[開発ビルドの手順](#開発と検証)

```powershell
.\target\release\examples\webview_protocol.exe socket
.\target\release\examples\webview_protocol.exe apc
```

Enter を押すと日本語入力欄のある HTML が表示されます。入力欄に文字を書き、上端の案内行をクリックして Enter を押すと、入力値を保ったまま HTML が移動し、表示領域が広がります。次の Enter で表示を解除し、もう一度押すとシェルへ戻ります。途中で終了するときは案内行をクリックして Ctrl+C を押します。[サンプルのソース](crates/surface-ipc/examples/webview_protocol.rs) · [配置の仕様](docs/protocol.md#webview-の登録と配置)

</details>

## 端末の操作と設定

- **タブとペイン**は左サイドバーのクリックや Lua のキー割り当てから操作できます。ペイン間の境界やサイドバーとの境界をドラッグすると、分割の比率やサイドバーの幅を変えられます。分割・閉じる操作では、端末の文字やペイン内 WebView がレイアウトの変化に追従します。Windows 11 の Desktop Acrylic ではウィンドウの外周やペイン間の隙間に背後が透けます。[キー割り当て](guide/docs/config/keys.md)
- **履歴**は通常画面で縦ホイール 1 目盛りにつき 3 行ずつ滑らかにスクロールします。出力に結びついた WebView と Kitty Graphics Protocol の画像も、文字と一緒に動きます。[スクロールの検証](docs/validation.md#ホイールの時間補間) · [画像表示](docs/kitty-graphics.md)
- **テキスト選択**では、ドラッグで範囲、ダブルクリックで単語、トリプルクリックで論理行を選べます。Alt+左ドラッグで矩形選択し、ボタンを離すと選択範囲をコピーします。HTTP・HTTPS のリンクと OSC 8 で付けたリンクはクリックで開きます。
- **シェル統合**では、OSC 133 を送るシェルで Ctrl+Alt+左クリックするとコマンドの出力をコピーできます。Lua の `on_command_finished` で終了コードを受け取れます。[シェル統合の設定](https://cotrin8672.github.io/laztty/config/#shell-integration) · [終了通知](https://cotrin8672.github.io/laztty/config/keys/#command-finished)
- **ウィンドウ**は上端にポインターを合わせるとタイトルバーが下に開き、Windows 11 標準と同じ見た目の最小化・最大化・閉じるボタンが現れます。最大化ボタンにポインターを合わせるとスナップレイアウトを選べます。タイトルバーのドラッグまたは本文の Ctrl+Shift+左ドラッグで移動し、縁をドラッグしてサイズを変更できます。エクスプローラーのファイルやフォルダーをペインへドロップすると、起動したシェルに合わせた形式でパスを挿入します。

起動シェル、配色、フォント、キーマップは `%USERPROFILE%\.config\laztty\laztty.lua` で設定します。通常起動のウィンドウはファイルを保存すると再読み込みします。[Lua 設定ガイド](guide/docs/config/index.md)

### Night Blue グリフ

端末内でも Night Blue を1文字で表示できます。背景ありは `U+10F000`、背景なしは `U+10F001` です。直後に空白があれば2セル分を使って描画し、続けて文字を置くと1セルに収まります。プロンプトやステータス行で大きく表示するには、グリフの後ろに半角スペースを1つ入れます。

```powershell
"A{0} B" -f ([char]::ConvertFromUtf32(0x10F000))
"A{0} B" -f ([char]::ConvertFromUtf32(0x10F001))
```

![laztty の実画面で、漢字と同じ2セル分の幅に表示した背景あり・なしの Night Blue グリフと、隣に文字を置いた1セル表示を比較](docs/images/laztty-night-blue-glyphs.png)

## 名前付きセッションと SSH

### SSH プロファイルで開く

```powershell
laztty --ssh devbox
laztty session new dev --ssh devbox
```

`devbox` は OpenSSH の `Host` 名です。Windows の OpenSSH クライアントが `%USERPROFILE%\.ssh\config` を読み、接続先、認証、踏み台などを決めます。タブに alias が表示され、ペインを分割すると同じ alias で新しい SSH シェルが開きます。新しいシェルの作業場所は通常の SSH ログインどおりです。[Windows の OpenSSH 設定](https://learn.microsoft.com/en-us/windows-server/administration/openssh/openssh-server-configuration)

設定でキーから開くには [SSH プロファイルのキーマップ](https://cotrin8672.github.io/laztty/config/keys/#ssh-profiles)を使えます。SSH オプションやリモートコマンドを渡す場合は、通常のプログラム起動として `laztty -- ssh -v devbox` のように実行できます。

### GUI を閉じても端末を残す

`laztty` や `laztty -- PROGRAM ARG...` で開いたウィンドウにも、自動でセッション名が付きます。ウィンドウを閉じた後は `laztty session list` で名前を調べ、`laztty session attach NAME` で戻れます。自分で名前を付ける場合は `laztty session new NAME` を使います。

名前付きセッションでは、同じ Windows ログオンの独立した laztty プロセスが mux、ConPTY、端末の画面と履歴を所有します。たとえば `work` で Neovim を使っている途中でウィンドウを閉じても、同じビルドから次のように戻れます。

```powershell
laztty session new work -- nvim
# ウィンドウを閉じた後、別のシェルから実行
laztty session list
laztty session attach work
```

`session new` で子プロセスを指定するときは `-- PROGRAM ARG...` を使います。`session list` は生きている名前を JSON 配列で表示します。別の GUI から同じ名前に attach することもできます。同じペインを開いていても、各 GUI は独立して履歴をスクロールできます。ペインが OSC 52 で送ったテキストは、そのペインを選択してフォーカスしている GUI のクリップボードに届きます。1 MiB を超える書き込みは分割して転送し、全体が揃ってから反映します。OSC 52 の読み取り要求は同じ GUI が `clipboard_read` の設定（既定は確認ダイアログ）に従って答えます。

キーマップや GUI の接続なしでも、別のシェルからペインを調べ、分割やタブ作成ができます。

```powershell
laztty session panes work
laztty session split work --pane-id 0 --right
laztty session new-tab work -- nvim
```

`panes` はタブとペインの ID、作業ディレクトリ、プログラム、セル位置を JSON で返します。`split` と `new-tab` は `--cwd` と `-- PROGRAM ARG...` を受け取り、作ったタブとペインの ID を返します。コマンドを省略するとセッションの既定プログラムを起動します。作業ディレクトリを省略すると分割は元ペイン、タブ作成はセッションの開始時のディレクトリを使います。

[smart-splits.nvim との連携](integrations/neovim/README.md)では、Neovim の起動時に開いた接続を使って、フォーカス移動とサイズ変更をサーバーに送ります。Neovim はペインに `IS_NVIM` を設定します。[キーに関数を割り当てる](https://cotrin8672.github.io/laztty/config/keys/#key-functions)と、この値を見て同じキーを Neovim の中と外で使い分けられます。

最初の GUI が端末サイズを決めます。別のウィンドウにサイズを合わせるには `laztty session attach work --take-size` を使います。個々のペインやタブを明示的に閉じるとその子は終了します。セッション内の全プログラムを終了するには `laztty session close work` を使います。サーバープロセスの停止や Windows の再起動で子プロセスは終了します。

### サーバー停止後に作業場所を戻す

通常権限で作ったローカルの名前付きセッションは、同じ Windows ユーザーと同じビルドで復旧できます。配布版の更新後も、保存時のランタイムが残っていて検証に成功すれば、そちらに処理を引き継ぎます。GUI を閉じただけなら `laztty session attach work` で実行中のセッションに戻れます。更新後に `recover --list` の理由欄に `different build` と出た場合は、保存時の実行ファイルで復旧してください。保存が不要なら、更新後の実行ファイルでも明示的に破棄できます。

```powershell
laztty session recover --list
laztty session recover work
```

復旧すると、保存したタブと分割に、現在の設定の既定シェルが開きます。非表示のタブは初めて表示したときに起動します。ペイン作成時の作業ディレクトリがなくなっていれば、復旧コマンドを実行した場所を使います。シェルの起動に失敗したペインはクリックで再試行できます。SSH のペインをクリックするとローカルシェルを開きます。SSH 共有セッションは保存しません。

画面履歴、実行中のプロセス、未保存の編集内容は復元されません。対応アプリは [`program_resume`](https://cotrin8672.github.io/laztty/config/reference/#program-resume) を有効にすると、OSC 7577 で報告した引数と作業ディレクトリで起動し直せます。既定は無効です。`ask` なら再起動前に内容を確認できます。保存を破棄して同じ名前を使い直す場合だけ、`laztty session recover work --discard` を実行してください。

### 別の Windows PC から名前付きセッションに接続する

セッションを動かす Windows PC で共有を指定します。

```powershell
laztty session new work --ssh-share
```

手元の Windows PC から、OpenSSH で接続できるホスト名または SSH 設定のエイリアスを指定します。

```powershell
laztty session list --via-ssh desktop-home
laztty session attach work --via-ssh desktop-home --take-size
```

`attach` と `list` では従来の `--ssh` も `--via-ssh` の別名として使えます。

手元の OpenSSH クライアントには確認済みのホスト鍵と非対話で使える認証を設定してください。接続先では Windows OpenSSH Server のコマンド実行環境から、セッションを作った版と同じ `laztty.exe` を PATH で起動できる必要があります。接続先のデスクトップと SSH では同じ Windows ユーザーと同じ整合性レベルを使います。手元の laztty は同じプロトコル版に対応していれば接続できます。[Windows OpenSSH の設定](https://learn.microsoft.com/en-us/windows-server/administration/openssh/openssh-server-configuration)

手元の GUI を閉じても接続先の端末は動き続けます。セッションを作ったログオンからは、`laztty session attach work --ssh-share` で開き、`laztty session close work --ssh-share` で終了できます。共有セッションのローカル一覧は `laztty session list --ssh-share` で確認できます。

ローカルでは、通常起動と `session attach` のどちらでも履歴検索、選択コピー、コマンドパレット、[ペイン内 WebView](docs/session-server/surface.md) を使えます。

`--via-ssh` でも、接続ごとに実行を許可すると、共有セッション内の Orzma アプリや `laztty view` のフォームを手元の WebView2 で開けます。共有セッションの参加者は同じフォームに回答したり、アプリが公開する RPC をページから呼び出したりできます。セッションの操作を任せられる相手とだけ共有してください。入力途中の内容はウィンドウごとに独立し、切断すると消えます。SSH 経由ではインライン HTML と登録ディレクトリに対応します。[共有範囲と再接続](docs/session-server/surface.md#ssh-で開く)

## TUI との連携

### 対応 TUI とのドラッグ＆ドロップ（OSC 72）

ConPTY 同梱版では、エクスプローラーなどから対応 TUI のペインにファイル、リンク、テキスト、PNG をドロップできます。通常のシェルにファイルをドロップすると、ファイルのパスを入力します。名前付きセッションに接続したウィンドウでも同じ操作が使えます。

対応 TUI からファイルをドラッグすると、同じ Windows マシンではファイルパスを、SSH 先からはファイルの内容を Windows の仮想ファイルとして渡します。SSH 先の対応 TUI も、ドロップされたローカルファイルやディレクトリの内容を要求できます。[kitty の仕様](https://sw.kovidgoyal.net/kitty/dnd-protocol/)

### Kitty Text Sizing

ConPTY 同梱版では OSC 66 の文字サイズと幅の指定が使えます。ペイン内で PowerShell の次の行を実行すると、`Hello` が 2 倍の高さで表示されます。

```powershell
[Console]::Write("`e]66;s=2;Hello`a`r`n`r`n")
```

明示幅、分数倍率と位置合わせ、部分描画に対応しています。`w=0` の文字幅は Ghostty の Unicode テーブルに従います。画面を縮めて複数行の文字が途中で分断される場合は、その文字を消去します。対応確認には、プログラムからのカーソル位置照会（CPR）を使えます。[Kitty Text Sizing の仕様](https://sw.kovidgoyal.net/kitty/text-sizing-protocol/)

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

Rust stable の MSVC ツールチェーン、Visual Studio Build Tools、Windows SDK、Git、Zig が必要です。固定版とセットアップ手順はビルドガイドを参照してください。[Windows での開発ビルド](docs/build.md#必要なツール)

リポジトリのルートで、ConPTY を同梱した開発用の配布フォルダーを作れます。

```powershell
uv run --script tools/build_windows.py
.\target\windows-x64\daily\laztty.exe -- powershell.exe
```

配布フォルダーには `laztty.exe`、`conpty.dll`、`OpenConsole.exe`、LuaLS の型定義 `types/laztty.lua` が入ります。Windows 標準の ConPTY を使って直接起動する場合は `cargo run --locked --release --bin laztty -- powershell.exe` を実行します。

Night Blue のグリフを再生成するには `uv run --script tools/generate_night_blue_font.py` を実行します。アプリアイコンと背景なしの SVG から内蔵カラーフォントを生成します。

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
| [laztty ドキュメント（GitHub Pages）](https://cotrin8672.github.io/laztty/) | [ガイドのソース](guide/docs/index.md)。 設定例・キー・色・LuaLS 型定義・Orzma v2 の開発プレビュー・検査の読み方。 |
| [GPU・グリフの検査](docs/glyph-audit.md) | 使用アダプター、2 書体の収録文字のピクセル検査、絵文字とフォールバック |
| [端末描画](docs/rendering.md) | Rune の描画経路と過去の実機比較 |
| [VT エンジン](docs/vt-engines.md) | Ghostty への移行と端末コアの測定 |
| [Surface プロトコル](docs/protocol.md) | HTML の登録、APC とソケットでの配置、フォームの JSON 応答 |
| [Kitty Graphics Protocol](docs/kitty-graphics.md) | ConPTY 同梱版で画像を表示する例、転送媒体、描画順と検証結果 |
| [今後の検証項目](docs/roadmap.md) | Kitty Graphics Protocol の転送媒体とスクロール時の描画計測 |

ガイドを手元で読むには、`guide/` で `uvx --from zensical==0.1.5 zensical serve` を実行します。
