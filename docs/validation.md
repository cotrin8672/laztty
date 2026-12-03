# Windows での検証

2026-12-03 に Windows 11 x64（build 26300）、Ryzen 7 5700X、GeForce RTX 4060、1920×1080・60 Hz のデスクトップで確認した。テストは通常の実行ファイルを別プロセスとして起動する。日本語や記号は表示と保存内容の両方を調べた。

## CLI と入力

デスクトップを操作せずに日常の端末操作を検証するには、Nushell・Neovim・bat を PATH に置いて次を実行する。ConPTY に直接入力を送り、貼り付け・割り込み・リサイズ・スクロール履歴・文字色・日本語の保存結果を調べる。

```powershell
cargo test --locked -p laztty-core --test conpty -- --include-ignored --test-threads=1
```

普段の設定で WezTerm と laztty に同じ SGR 出力を送り、96 DPI・11 pt で実線、二重線、波線、点線、破線の位置と形を比較した。9×18 px のセル8個分で、指定色の画素を抽出した結果は5種類とも一致した。さらに、設定済みの Neovim 0.12.5 で `日本語 diagnostic` に診断を付け、エディターが指定した色 `#ff4080` の波線が全角文字を含む17列に表示され、続く ` range` には伸びないことを両端末で確認した。

### 普段の設定での確認

同じ Windows セッションで、普段使用している WezTerm の Lua 設定と、設定ファイルを追加していない laztty を比較した。両方とも最大化で起動し、96 DPI のクライアント領域は 1920×1080、UDEV Gothic 35NFLG 11 pt のセル寸法は 9×18 px。本文の原点はどちらも (0,1)、表示範囲は 213 列 × 58 行だった。

![同じ ANSI・日本語出力の上部を実寸で比較。上が WezTerm、下が laztty](images/wezterm-comparison.png)

11 pt の太字は、暗背景のプロンプトと和文の両方で WezTerm に対するインク量の差が −0.04% だった。異なる倍率のモニター間を移動中の IME は未検証。選択は新規出力と縦スクロールに追従し、列数変更で折り返しが変わった場合は解除する。[太字の実寸比較と測定方法](rendering.md#太字の比較)

- 引数なしで Nushell・Acrylic・最大化を確認。Ctrl+テンキーのプラスで 213×58 から 192×55 に変わり、Ctrl+0 で元に戻った。Ctrl+Shift+B の前後で DWM の背景種別を読み取り、Ctrl+Shift+N で全画面に入って最大化ウィンドウに戻ることを確認した。
- 履歴検索では、両端末に同じ260行を出力した。選択した単語で Ctrl+Shift+F を開き、Enter・Ctrl+P・Ctrl+N・↓ で同じ3件を往復した。日本語 IME で「にほん」を確定すると該当行が表示され、Esc 後には入力途中だった Nushell コマンドを実行できた。laztty では別途 10,020 行を出力し、検索中に届いた行の右端で折り返す語が見つかり、続けて180行流れても一致箇所が見えることを確認した。
- 下部ステータス行は Nushell で日本語名のフォルダーに移動すると更新され、元のフォルダーに戻ると同じ表示に戻った。Neovim の起動・終了に伴うアイコンの切り替えを実画面で確認した。本文、ステータス行、本文の順にクリックし、Neovim には本文の 2 回だけが届いた。
- 普段の WezTerm と laztty で Ctrl+Shift+P を押し、コマンドパレットを実ウィンドウで確認した。laztty では入力途中の Nushell コマンドを残したまま日本語の検索を取り消し、そのコマンドを実行した。次に `font size` で絞り込み、下矢印・Enter で文字を縮小して、実際の行数・列数が増えた。設定済み Neovim の挿入モードでは `acrylic` の検索結果をクリックし、DWM の背景種別が変わり、保存ファイルに検索文字が含まれないことを確認した。
- マウス入力を有効にした Neovim で左・中・右ボタンに異なる行移動を割り当てた。普段の WezTerm と同梱プロファイルの laztty では左だけが届き、`--no-config` の laztty では3ボタンとも届いた。
- ユーザー設定を読み込んだ Nushell から普段の `nvim daily.txt` を実行した。Neovim は 44 個のスクリプトを読み込み、日本語・罫線を編集して保存できた。実際のキー入力で Alt+X と Ctrl+Space が Neovim の挿入モードの割り当てに届き、保存した文字列でも照合できた。その後に同じ Nushell で別のコマンドを実行した。
- PATH 上の中継プログラムを経由して起動した Nushell で、`sleep 30sec` を Ctrl+C で中断した。中継プログラムが先に終了しても、シェルとペインが残ることを確認した。
- エクスプローラーの実ウィンドウから「日本語 drop proof.txt」をドロップし、Enter を押すと Nushell が完全なパスを1引数として受け取った。Windows のファイルリストによる複数ドラッグでは、両端末の Neovim に同じ順序・引用形式で挿入された。laztty では Nushell と PowerShell が空白、日本語、アポストロフィ、ドル記号、セミコロンを含むパスを正確に読み戻した。引用形式は起動時のプログラムと代替画面の状態で選ぶ。
- 400行に異なる色を付け、実画面から行番号を読み取った。両端末とも Shift+PageUp で先頭が244行目から186行目になり、100行の追加出力後もその位置を維持した。50行目の検索では45行目から表示し、Esc 後と検索を開き直したときも同じ位置を確認した。Ctrl+Shift+K 後は Shift+PageUp で古い出力に戻れず、入力途中のコマンドを完成させて実行できた。新たに200行出力した後、Neovim 内で同じキーを押してもファイルを編集・保存でき、終了後は親シェルの履歴をさかのぼれた。
- 普段の Nushell で同じコマンドを入力し、Ctrl / Alt と矢印・削除キーなど15通りを使って、編集後に実行された引数を比較した。両端末で `gamma` の末尾の Ctrl+H は `gamm` を残し、Ctrl+Backspace は単語全体を消した。修正前の laztty はどちらも単語全体を消していた。普段の設定の Neovim が受け取った15通りのキー名と個数も一致した。
- PowerShell の `[Console]::ReadKey()` で Ctrl+I と Tab、Ctrl+M と Enter、Ctrl+H と Ctrl+Backspace を区別できた。独立した矢印キーの Alt+←/→ は laztty が拡張キーの情報を保持し、PowerShell に届く。今回の WezTerm では Windows の入力レコードには現れたものの、この .NET API からは取得できなかった。Nushell と Neovim では両端末に届いた。
- Nushell で文字列を入力している途中に Ctrl+Q → x で終了確認を開き、取り消して入力を続けた。未割り当ての Ctrl+Q → z はシェルに届かず、1 秒以上待ってからの x は通常の文字として保存された。最後に同じ操作で終了を選び、テストウィンドウが閉じた。
- マウスのダブルクリックで単語だけ、トリプルクリックで論理行がハイライトされた。選択中の Ctrl+C は実行中の子へ割り込みを送らず、解除した後は届いた。ここでは既存のユーザーのクリップボード内容を保つため、選択時だけ一時的にクリップボードをロックした。別のテストで Windows の UTF-16 メモリから日本語・CRLF を読み戻し、PowerShell へ 2 回貼り付けた。独立したウィンドウステーションの作成はこの環境の権限で拒否され、そちらを使うネイティブのクリップボード所有権の試験は未確認。
- ConPTY 経由の貼り付けで、Nushell が複数行の先頭を勝手に実行する不具合を再現して修正した。Neovim の複数行の貼り付けと、日本語 IME で未確定文字を表示・変換してから確定する経路も試験している。
- 両端末で同じ Neovim の同じファイルを120行目で開き、`set mouse=` で下・上にホイールを1目盛りずつ送った。修正前の laztty は120行目のままだった。修正後は両方とも120→123→120行と動いた。`set mouse=a` では両方ともエディタに割り当てた7行移動が働いた。laztty では半目盛り2回で3行進み、Shift+ホイールではエディタのカーソル位置を保った。
- 実際の日本語 IME で Neovim の4行目・9列目に `nihon` を入力した。普段の WezTerm と laztty の両方で、未確定文字の背景に設定色 `#ffbd5e` を検出し、Windows の候補が入力位置の下に現れることを画面でも確認した。Enter で確定するまでエディタのバッファには入らず、次の入力を Esc で取り消した後も1文字を重複なく確定できた。右端・全角・結合文字・非表示カーソルは端末グリッドのテストで確認した。
- 日本語 IME の候補を開いたままウィンドウ幅を 740 px から 310 px に縮めた。両端末とも Neovim の挿入位置が4行45列から5行13列へ折り返され、候補一覧はその直下に表示された。テスト用プロファイルを 11 pt から 14 pt に変更すると5行19列に追従し、確定、取消、再入力ができた。
- 「きょうはてんきがいいです」を変換し、右矢印で2番目の文節を選んだ。laztty は Windows IME が指定した文節に下線を引き、候補一覧をその先頭の下に移した。WezTerm では一覧は文全体の先頭に留まった。両方で確定まで Neovim の入力行が保たれ、Enter で選択結果が届いた。
- 96 DPI の2台のモニター間で、候補一覧を開いたままウィンドウを移動した。文字を一段拡大した両端末で、未確定文字の先頭は移動前後ともクライアント座標 (80, 58) だった。laztty は修正後、追加のキー入力なしで候補一覧も移動先の入力行の直下に表示し、そのまま確定できた。同じ操作で WezTerm の候補一覧は移動先の入力行直下には見えなかった。
- Nushell では復元ウィンドウを画面の右下に寄せ、最下行に入力途中のコマンドを置いた。日本語 IME の候補一覧を開いたまま 96 DPI の2画面間を往復し、laztty では出発時・移動先・復帰時のすべてで一覧が入力行の上に表示された。WezTerm では移動先で入力行の上に一覧を検出できず、戻ると再び表示された。確定の Enter の後に英字を追記し、次の Enter で Nushell に渡った引数をファイルで照合した。さらに未確定の入力を Esc で取り消して打ち直し、両端末で引数が正確に `ニホンゴ` になった。

```powershell
uv run --script tools/build_windows.py
$binary = ".\target\windows-x64\1.25.261109001\laztty.exe"
uv run --script tools/check_daily_windows.py --interactive --binary $binary
uv run --script tools/check_edit_keys_windows.py --binary $binary
uv run --script tools/check_drop_windows.py --binary $binary
uv run --script tools/check_underlines_windows.py --binary $binary
uv run --script tools/check_zoom_windows.py --binary $binary
uv run --script tools/check_search_windows.py --binary $binary
uv run --script tools/check_scrollback_windows.py --binary $binary
uv run --script tools/check_copy_mode_windows.py --binary $binary
uv run --script tools/check_links_windows.py --binary $binary
uv run --script tools/check_launcher_windows.py --binary $binary
uv run --script tools/check_resize_windows.py --binary $binary
uv run --script tools/check_snap_windows.py --interactive --binary $binary
uv run --script tools/check_wheel_windows.py --binary $binary
uv run --script tools/check_ime.py --compare --binary $binary
uv run --script tools/check_ime.py --compare --resize --binary $binary --evidence target/measurements/ime-reflow
uv run --script tools/check_ime.py --compare --clauses --binary $binary --evidence target/measurements/ime-clauses
uv run --script tools/check_ime.py --compare --move-monitors --binary $binary --evidence target/measurements/ime-monitor
uv run --script tools/check_shell_ime_windows.py --binary $binary
uv run --script tools/compare_windows.py --interactive --side-by-side --binary $binary
```

異なる表示倍率での Neovim・Nushell の検証には、それぞれ `--move-monitors --require-mixed-dpi`（`check_ime.py`）と `--require-mixed-dpi`（`check_shell_ime_windows.py`）を指定する。実効 DPI が異なるモニターを優先して選び、移動後はテストウィンドウ自身の DPI と未確定文字の寸法も確認する。この PC では両方とも 96 DPI のため、混在試験は未実施。

### 最小設定での機能検査

| 場面 | 確認した動作 |
| --- | --- |
| キーボードで履歴を選択 | 普段の設定の WezTerm と laztty に同じ 200 行を出力。入力途中で Ctrl+Shift+X、`g` を押し、履歴先頭への移動と Shift+V・下矢印による行選択を画面の背景色で照合した。Esc と `y` の両方で最新画面に戻り、子が受けた入力は前後でつないだ `startend` のみ。`y` の比較中はユーザーのクリップボードをロックした。コピー対象になる文字列は端末グリッドのテストで文字・行・矩形について別途照合した。 |
| Nushell 0.114.1 | プロンプトでコマンドを入力し、`rg -n` の行番号、`git --version`、`bat` の日本語出力を実ファイルで照合 |
| Neovim 0.12.5 | Nushell から起動して全角文字・罫線・アクセント付き文字を編集。ウィンドウを広げるとエディタの認識が 100×30 から 110×32 に変わり、保存してプロンプトに復帰 |
| fzf | 3 行をパイプで渡し、TUI の検索欄に `omega` を入力。Enter で選んだ 1 行がパイプの次のコマンドに到達 |
| 日本語 IME | テストウィンドウで `nihon` と入力し、未確定の文字が Neovim のバッファに入らないことを確認。変換候補を表示して Enter で確定すると選んだ日本語が届く |
| ランチャー | WezTerm と laztty で Nushell の作業場所を「日本語 work」に移し、入力途中に Ctrl+Shift+T を押した。Esc で取消後、再度開いて `/nw wnd` で New Window を実行。元の入力行を実行して親を閉じ、新しいウィンドウで同じフォルダーを確認した。laztty ではさらに、設定に登録した cmd.exe を番号キーから起動し、そのフォルダーへのファイル出力を確認した |
| Web リンク | 普段の WezTerm と laztty で、日本語の OSC 8 ラベルと画面右端で折り返した HTTP URL をそれぞれ左クリック。既定のブラウザーによるローカルのテストページの読み込みとタブの終了を確認。ラベル上のドラッグでは選択色が表示され、ブラウザーへのリクエストは発生しなかった。Neovim 内では URL のクリックが2行3列のマウス操作としてエディタに届いた |
| グリフ | `/` と `\` の傾き、全角セル、罫線の連続、Powerline の端を実ウィンドウと GPU の読み戻しで検査。[比較条件と画像の再現方法](rendering.md) |
| ウィンドウ移動と矩形選択 | 普段の WezTerm と laztty の復元ウィンドウで、Alt+左ドラッグで 3 行 × 4 列を両方向に選択し、Alt+Shift+クリックで同じ始点から 6 列に広がることを実画面で確認。Ctrl+Shift+左ドラッグでは寸法を保ってウィンドウが移動した。選択色の検査中はクリップボードをロックした。行ごとのコピー内容・全角文字・結合文字は端末グリッドのテストで照合。 |
| ドラッグ中の入出力 | 両端末で起動時の最大化を解除し、右下をつかんだまま拡大・縮小。子プロセスが報告したサイズは両方とも 80×25 → 92×28 → 104×31 → 86×26。laztty は各サイズで右端と折り返し先の色を実画面で確認。ボタンを押したままポインターを静止させても新しい出力が描画され、離した直後のキー入力も子に届いた。 |
| Lua | 実際に生成したウィンドウでシェル、キー割当、Acrylic とコマンドライン上書きを確認。編集中の不正な Lua を経てファイルを置き換えると、同じプロセスで設定が切り替わる |
| 色 | ANSI 16 色、拡張 240 色、True Color 4 色をデスクトップの RGB と照合。実際の bat の自動配色に加え、Neovim の同梱テーマで Rust の構文に複数の色相を確認 |

各 GUI 検証は Windows のデスクトップセッションで一つずつ実行する。`check_windows.py` は PATH 上の `nu`、`nvim`、`rg`、`git`、`bat`、`fzf` を使う。`check_ime.py` は日本語 IME が利用できる状態でテスト専用ウィンドウを一時的に前面に出し、キー入力で候補を操作する。変換結果は IME の辞書に依存する。

```powershell
cargo build --locked --release
uv run --script tools/check_windows.py
uv run --script tools/check_config_windows.py
uv run --script tools/check_colors.py
uv run --script tools/check_ime.py
```

## 背景の透過と Acrylic

赤・緑・4 px 幅の白黒の縞を描いたテストウィンドウに端末を重ね、デスクトップ合成後のピクセルを採取した。下地の縞の明暗差は 255。端末を重ねた結果は不透明で 0、通常透過（不透明度 0.35）で 166、アクティブな Acrylic（同 0.35）で 0 だった。Acrylic では下地が赤の位置と緑の位置で測定色が異なり、細かい縞はぼけていた。他のウィンドウにフォーカスすると同じ Acrylic 面を Windows が単色 RGB(62, 63, 64) で描画した。四つの状態すべてでシアンの文字は 913 ピクセル、明示的なマゼンタのセル背景は 5,377 ピクセルが元の色から各成分 ±5 以内に収まった。

既定のウィンドウで Windows の非クライアント領域が上端に 7 px 残っていた。修正後は 96 DPI でクライアント領域が y=0 から始まり、上辺・角のリサイズと最大化時の 1920×1080 の描画領域を確認した。

個人設定の WezTerm（左）と laztty（右）で同じ作業ディレクトリから Nushell を起動し、最大化を解除して実ウィンドウを並べた。両方ともクライアント領域は 720×481 px、本文は 80 列 × 25 行。右にフォーカスがあり、左は非アクティブ。表の色は子プロセスに渡す色設定に依存する。laztty の同梱設定は `color_output = 'always'` を指定している。

![同じディレクトリで ls crates を実行した Nushell。左が WezTerm、右が laztty](images/daily-side-by-side.png)

同じ 720×481 px で文字サイズを一段拡大すると、両端末で Neovim の表示領域は 80 列 × 25 行から 72 列 × 24 行に変わった。標準の文字サイズでクライアント領域の高さを 460 から 500 px まで 1 px ずつ変えると、両端末とも 469 px で25行、487 px で26行になった。修正前の laztty は本文の下に常時 12 px の余白を確保し、この2箇所で1行少なく表示していた。

最大化した 1920×1080 の実ウィンドウで、Ctrl とテンキーのプラス・マイナスを使い、個人設定の 11 pt から8段拡大し、そこから13段縮小した。各段階で画面上の4文字分の色帯から測ったセル寸法・描画原点と、Neovim が報告する列数・行数が一致した。8段拡大時は両方とも 19×37 px・101列×28行、標準から5段縮小時は 5×11 px・384列×97行。拡大中の Ctrl+Shift+R で倍率を保ち、Ctrl+0 で元の 9×18 px・213列×58行に戻った。

96 DPI で最大化したとき、両端末の外枠は画面の各辺から 8 px はみ出し、DWM が返す可視枠はクライアント領域と同じ 1920×1080 だった。復元時は上端に帯がなく、左右と下に 1 px の可視枠がある。実際に両端末で上端から 4 ピクセル目をドラッグすると上辺が 18 px 動き、すぐ下の 5 ピクセル目からドラッグすると先頭行を選択できた。修正前の laztty は先頭の 8 px をリサイズに使っていた。

### Windows のスナップと全画面

既定の下部ステータスバーは Windows のタイトルバー領域として扱う。非表示の別デスクトップで配布版を起動し、最大化（1920×1080）と復元（720×481）のそれぞれで実際のウィンドウに `WM_NCHITTEST` を送った。下端から 9 px の点は `HTCAPTION`、22 px の点と本文中央は `HTCLIENT` を返した。この検査では物理マウスを動かしていない。

普段の設定の両端末で、Nushell のコマンドを途中まで入力し、Win+左・右でスナップと解除を行ってから残りを入力した。1920×1080・96 DPI で左右とも可視枠は 960×1080、子プロセスの端末は 106 列×58 行だった。解除すると元の位置・寸法と 80 列×25 行に戻った。各操作で子プロセスが受け取った引数は `back` のままだった。

スナップ中に Ctrl+Shift+N で全画面にすると、両端末で本文が画面の先頭（y=0）から始まり、213 列×59 行になった。59 行目の下端は y=1061、ステータス行は y=1062 から始まる。修正前の laztty は上に 1 px を予約し、58 行目が y=1044 で終わっていた。最大化状態から同じクライアント寸法のまま全画面に切り替えた場合は、WezTerm と同じく本文の原点 y=1 と 213 列×58 行を保つ。どちらの経路でも全画面中のズームとリセットを行い、子が報告する列数・行数と先頭行・最終行の描画位置を照合した。

下図は、最大化した両ウィンドウをそれぞれアクティブにして撮影した下端の左右。中央の空き領域を省き、実寸で並べた。

![下端のステータス表示。上が WezTerm、下が laztty](images/status-comparison.png)

```powershell
powershell.exe -NoProfile -File tools/check-backdrop.ps1 -Interactive -Binary .\target\release\laztty.exe
```

## WezTerm との実行時比較

この節の起動時間・メモリ・入出力遅延は Direct2D を使っていた時点の測定値。Sugarloaf 版で実行した描画とピクセルの検証は[描画方式](rendering.md)に記載した。

### 普段の設定で最大化した場合

上の比較と同じフォント・Acrylic・個人設定・同じ 60 Hz の画面を使い、実際の設定が決める行数のまま測定した。下表は各 5 起動の中央値。laztty 配布ディレクトリに Microsoft の ConPTY 1.25.261109001 を同梱した。起動時間には各アプリの設定読み込みと同じベンチマーク子プロセスの立ち上げを含む。[全試行の JSON](measurements/personal-hosts.json)

| ホスト | 初回表示 ms | キー → 表示 ms | 1 万行 → 表示 ms | 子の write/flush ms | GUI の working set MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| laztty（213×58） | 441 | 16.58 | 47.33 | 27.77 | 51.6 |
| WezTerm（213×58） | 1,283 | 33.34 | 60.78 | 11.62 | 126.9 |

1 万行の書き込みは WezTerm の子プロセスが先に完了し、末尾の色は laztty のデスクトップ画面に先に現れた。以前の実装で Windows 内蔵の ConPTY を使った 3 回の中央値は、1 万行の表示が 209 ms、子の write/flush が 124 ms だった。

同じ同梱 ConPTY で、描画の変更前（`9dbe1f8`）と変更後も交互に 5 回ずつ測った。末尾の表示は 1 万行で 93.81 → 62.66 ms、10 万行で 210.60 → 147.00 ms。出力中の GUI プロセスの CPU 時間はそれぞれ 46.88 → 31.25 ms、187.50 → 218.75 ms だった。[変更前後の全試行と連続出力中の入力記録](measurements/output-latency.json)

### 出力が続いている間のキー入力

両端末で同じ Nushell 実行ファイルを通常設定で起動した。子プロセスが日本語・ANSI 色を含む画面全体を書き換えている間に、前面のテストウィンドウに Windows の `SendInput` で X キーを送った。子がキーを読んだ時刻と、応答色がデスクトップに現れた時刻を別に記録した。子の書き込み回数には、画面に提示されず次の更新に置き換わったものも含まれる。

| 各 5 回の中央値 | キー → 子の読み取り | キー → デスクトップ表示 |
| --- | ---: | ---: |
| laztty | 8.6 ms | 50.2 ms |
| WezTerm | 7.6 ms | 233.9 ms |

両端末とも全試行で入力の前後に画面が更新され続けた。`Ctrl+C` で子を止め、同じ Nushell から次のコマンドを実行してファイルが書かれるところまで確認した。計測では PATH の中継プログラムを避けて同じ Nushell 本体を指定した。普段の PATH を経由する割り込みは冒頭の日常操作の試験で確認した。

```powershell
uv run --script tools/bench_windows.py --interactive --personal-profile --rounds 5 --laztty $binary --json target/measurements/personal.json
uv run --script tools/check_output_windows.py --compare --rounds 5 --binary $binary --json target/measurements/busy-input.json
```

### 初期の単一ペイン実装で設定を揃えた場合

実行ファイルは両方とも通常の GUI ホストを使う。WezTerm は `20260810-043511-e723cf50` を独立プロセス・個人設定なしで起動。両方とも 100×30 セル、Cascadia Mono 12 pt とし、Acrylic 同士の比較では不透明度を 0.55 に揃える。

- **初期表示**はプロセス起動から同じ Python 子プロセスが描いた最初の背景色をデスクトップ上で観測するまで。
- **出力表示**は子が色指定や日本語を含む 1 万行を書き始めてから、末尾の画面に指定した色が実際に見えるまで。子の write/flush 完了は別に記録する。ConPTY による出力の合成も含む。
- **キー応答**は対象 HWND にキーを送り、子プロセスが入力を受けて画面の色を変え、合成後の 3 点で更新を検出するまで。キーボード機器の遅延は対象外。モニターの走査を直接測る計測器ではなく、デスクトップの読み戻しとポーリングの遅延を含む。
- **メモリと CPU** は GUI ホストプロセス単体の working set と CPU 時間を測る。シェル、ConPTY、GPU メモリは別勘定。アイドル CPU は初期表示後の 1 秒の CPU 時間を 1 コア基準の割合で表す。

各ラウンドでホストの起動順を反転する。実行中はテスト用ウィンドウが前面に出る。各試行の生データは JSON に保存される。

この環境での 5 回の中央値。キー応答は各回 8 入力の中央値から計算した。[全 20 試行の記録](measurements/hosts.json)

| ホスト | 初期表示 ms | キー応答 ms | 1 万行表示 ms | 子の write/flush ms | 出力時ホスト CPU ms | Working set MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| laztty・不透明 | 354 | 16.95 | 145 | 68.0 | 62.5 | 47.3 |
| WezTerm・不透明 | 585 | 33.31 | 248 | 11.2 | 500 | 97.4 |
| laztty・Acrylic | 353 | 16.59 | 162 | 68.3 | 31.3 | 47.5 |
| WezTerm・Acrylic | 578 | 33.26 | 231 | 11.4 | 469 | 97.3 |

キーを押して色が変わるまでの差は、この 60 Hz 画面でおよそ 1 フレーム。出力完了まで子がブロックされた時間は WezTerm のほうが短かった。両者は ConPTY の配布バージョンも異なり、この結果だけで差を VT 処理や描画に帰属することはできない。1 秒間のアイドル CPU 使用率の中央値はすべて 0% だった。

```powershell
uv run --script tools/bench_windows.py --interactive --rounds 5 --hosts laztty wezterm laztty-acrylic wezterm-acrylic --json target/measurements/hosts.json
```
