# 既存クレートで引き取れる処理

## Sugarloaf の移行範囲

作業ツリーの通常描画は Sugarloaf の FontLibrary と Swash に移行した。端末の列幅、ベースライン、アイコンのはみ出しを扱うコードは laztty にある。従来から図形として描いていた罫線・Powerline には Sugarloaf の sprite を使い、U+E0B9 は選択フォントの字形を使う。[フォント処理](../crates/terminal-render/src/text.rs)・[図形の対象](../crates/terminal-render/src/grid.rs)

### 移行前の実装と比較測定

通常起動では Sugarloaf 0.5.32 の GPU グリッドが字形のアトラス、セル背景、文字・カーソル・ステータスバーの合成を担当する。wgpu/DX12 から DirectComposition に提示する。文字の形を作る手前には laztty のコードが残っている。`text.rs` は書体・セル寸法・フォールバック、`glyph_mask.rs` は FreeType を使う単一字形、`sugar_text.rs` は通常字形と DirectWrite/Direct2D による複雑な文字列の描画をつなぐ。3 ファイルはテスト込みで 923 行ある。[通常の描画経路](../crates/terminal-render/src/lib.rs)・[グリッドへの登録](../crates/terminal-render/src/sugar_grid.rs)・[字形アダプター](../crates/terminal-render/src/sugar_text.rs)

| 同梱版の API | 引き取れる部分 | 固定セル端末で確認すること |
| --- | --- | --- |
| `FontLibrary` と再公開された `swash` | 書体の探索・フォールバック、シェーピング、ビットマップ生成。既存のグリッドは生成済みの字形と描画位置を受け取れる | UDEV Gothic 35NFLG のセル寸法とベースライン、合成太字、結合列、カラー絵文字、私用領域のアイコン。まず字形生成層だけを同じグリッドにつないで比較できる。[FontLibrary](../vendor/sugarloaf-0.5.32/src/font/mod.rs)・[アトラスの入力型](../vendor/sugarloaf-0.5.32/src/grid/atlas.rs) |
| `Text` | 文字列の組版、字形生成、アトラスと描画をまとめて提供する | 比例幅で字を進め、文字列の先頭の文字で書体を解決する。全角セルやフォールバックをまたぐ行をそのまま一度の `draw` に渡すと、端末の列境界・書体選択と異なり得る。[Text の実装](../vendor/sugarloaf-0.5.32/src/text.rs) |
| `sprite::rasterize` | laztty が Direct2D で作る罫線と Powerline 図形の候補。外部依存の追加が要らない | 既にフォントから描いている細い斜線 U+E0B9 にまで適用すると字形が変わる。置換対象を現在の図形集合に絞り、セル端と隣接行の接続を比較する。[現在の図形](../crates/terminal-render/src/grid.rs)・[Sugarloaf の Powerline](../vendor/sugarloaf-0.5.32/src/sprite/powerline.rs) |

UDEV Gothic 35NFLG を 11 pt・96 DPI で実際に描いて比較した。現在の字形アダプターと Sugarloaf `Text` の CPU 描画を同じ背景上で比較した値で、通常のウィンドウは GPU グリッドを使う。現行のセルは 9 × 18 px、Sugarloaf の `compute_cell_metrics` に行高倍率と表示倍率をともに 1 として渡した結果は 9 × 17 px だった。下の画像の枠は現行のセル寸法に合わせている。

| 入力 | 現在の描画 | Sugarloaf `Text` の実測 |
| --- | --- | --- |
| 通常の `A` と「日」 | 半角 9 px、全角 18 px 刻み | 両字とも濃度の合計とインク画素数が一致したが 1 px 上に描いた。「日」の次の文字は 14.98 px 先に置く |
| `󰙰`（U+F0670） | インストール済み UDEV の書類アイコン。インク寸法 11 × 13 px | 同じ書体から同じ寸法の字形を取得できた |
| 太字の `A` | 設定どおり通常書体を太らせた。α値の合計 11,952 | ファイル上の Bold 書体を選んだ。黒背景に白で描いた濃度の合計 10,868 |
| `1️⃣` | 2 セル（18 px）の中に 16 × 15 px のカラー字形 | 3 つの描画インスタンスに分かれ、文字送りは 26.96 px |

![UDEV Gothic 35NFLG の現行字形と Sugarloaf Text の実ピクセルを原寸と4倍で比較。水色の線が割り当てたセルの範囲](images/sugarloaf-font-comparison.png)

固定セルの位置を維持しながら保守コードを減らす候補は、`FontLibrary` と Swash から得た字形を既存の GPU グリッドに渡す経路。セル幅・太字・複合絵文字までこの組み合わせで再現できるかは、別の比較が必要になる。

Rio 自身の端末本文は `rio-grid` を通す。同じ書体・スタイルが続く範囲をまとめて組版し、端末グリッド上に字形を置く。上の画像は移行前の laztty と Sugarloaf の汎用 `Text` の比較である。

この PC の個人設定で `wezterm ls-fonts --text '=> != -> === fi'` を実行すると、UDEV Gothic 35NFLG の `=>` は各列を 9 px に保ったまま `SPC` と `equal_greater.liga` に、`!=` は `SPC` と `exclam_equal.liga` に置き換わった。`fi` は独立した 2 字形だった。移行前の laztty は各セル内だけを組版していた。現在は既存の Swash 公開 API で同じ属性の ASCII 記号列をまとめて組版し、従来の字形生成・Sugarloaf アトラスへ渡す。11 pt・96 DPI の実 GPU 読み戻しで `=>`・`!=`・`->`・`===` の字形 ID 1610・1538・1507・1608 が WezTerm の結果と一致し、単独文字とは異なる画素になった。キャレット、部分選択、色の境界では独立した字形へ戻り、E0B9・全角文字・VS16 絵文字の隣接画素は変わらなかった。[現在の経路と GPU 検証](rendering.md#現在の演算子リガチャ)

Windows で `rio-grid = "=0.5.32"` を単独の検証用 Cargo パッケージに追加し、同梱の Sugarloaf を指定して `cargo check --offline` が成功した。ここで確認したのは両クレートを一緒にビルドできることまでである。

同梱版と同じ `rio-grid` 0.5.32 で Cargo の依存解決を確認した。単一の Sugarloaf に統一できるが、`rio-backend` 経由で `rio-vt` も加わる。`GridGlyphRasterizer` の公開 API は生成とキャッシュの消去で、字形のビットマップだけを取得する API は公開されていない。公開されている `build_row_fg` は Rio の行・セル・スタイル表・付加情報と描画先を受け取る。従って行単位でこの経路を使うことと、既存のセルから字形生成だけ委譲することは別の統合になる。[rio-grid 0.5.32 のソース](https://docs.rs/crate/rio-grid/0.5.32/source/src/lib.rs)

WezTerm と同じ字形処理を使う案では `wezterm-font` の `blocking_shape` と `rasterize_glyph` が候補になる。このリビジョンの `wezterm-font` は WezTerm の設定・HarfBuzz・FreeType・Cairo にも依存する。[WezTerm のフォント API](https://github.com/wezterm/wezterm/blob/e723cf5005098fde4ef05cf73d7f40d29d85ad5f/wezterm-font/src/lib.rs)・[依存関係](https://github.com/wezterm/wezterm/blob/e723cf5005098fde4ef05cf73d7f40d29d85ad5f/wezterm-font/Cargo.toml)

## Windows ホスト・端末コア

設定監視、クリップボード、OSC 7 の復号、CLI 引数解析は、以下の調査に基づいてライブラリへ移した。

- `notify::RecommendedWatcher` が監視資源と終了処理を管理する。設定ファイルと祖先ディレクトリの変更だけを通知し、既存の 150 ms の集約後、再読み込み前に監視を登録し直す。存在する祖先を非再帰で監視するため、設定ディレクトリが未作成の場合や、削除・同名での再作成にも対応する。起動時も監視登録後に読み直す。[実装とファイルシステム試験](../crates/laztty/src/watch.rs)
- `clipboard-win::Clipboard::new_for(hwnd)` と `formats::Unicode` が所有 HWND、Unicode 変換、メモリの所有権を扱う。コピー対象と、貼り付け時の改行・bracketed paste の規則は既存の処理を使う。専用ウィンドウステーションでの往復試験は引き続き明示実行のみとし、利用者のクリップボードを使う検証は行っていない。[読み書き](../crates/laztty/src/clipboard.rs)・[往復試験](../crates/laztty/src/host/clipboard_test.rs)
- OSC 7 は `percent-encoding` で復号する。URL 全体を正規化する必要はなく、ドライブ表記、自機名と localhost の扱い、リモートを表示のみにする規則を維持する。不正な `%`、不正な UTF-8、復号後の制御文字は拒否して直前のディレクトリを保つ。[実装と試験](../crates/terminal-core/src/directory.rs)
- `clap` の宣言から引数解析・値の検証・ヘルプを生成する。設定ファイルより CLI を優先し、子プログラム以降はその引数として渡す。重複する設定は最後の指定を使い、`--config-file` と `--no-config` も指定順で解決する。次のウィンドウには clap が解析した明示設定を引き継ぎ、`--cwd` はアクティブなセッションから別途指定する。[実装と試験](../crates/laztty/src/options.rs)

キー入力と履歴検索は、下記の互換性の差があるため現行実装を維持する。以下は採用判断のために実施した比較の記録。

| 箇所 | 候補と適合範囲 |
| --- | --- |
| 設定ファイル監視 | `notify` 9.0.0 で通常保存と同一ディレクトリ内の一時ファイルによる置換を Windows 上で検出できた。存在しないフォルダーの初回登録は失敗し、監視中のフォルダーを削除・再作成してからの保存は、子の監視を登録し直すまで 0 件だった。OS ハンドル・監視スレッド・終了処理はライブラリに任せ、存在する親を監視して対象が現れたら登録し直す処理と、登録直後の読み直しを残す。既存の再読み込みタイマーで同じ保存の複数通知をまとめられる。[notify の Watcher](https://docs.rs/notify/9.0.0/notify/trait.Watcher.html)・[現行の監視](../crates/laztty/src/watch.rs) |
| OSC 7 の作業ディレクトリ | Windows で `url` 2.5.9 を試した。`to_file_path` で日本語、空白、ドライブの変換を任せられる。ただし自機名付き URL も UNC へ変換し、`%xx` は文字どおりのパスとして受け入れ、`%00` を NUL に復号する。自機名の正規化、リモートを表示のみにする規則、不正エスケープ・制御文字の拒否は残す。目的が手書きの復号ループだけの削減なら、より小さい `percent-encoding` と厳密な入力検査も候補。[url のファイル変換](https://docs.rs/url/latest/url/struct.Url.html#method.to_file_path)・[現行の OSC 処理と試験](../crates/terminal-core/src/directory.rs) |
| クリップボード | `clipboard-win` 5.4.3 の `Clipboard::new_for(hwnd)` で所有ウィンドウを指定でき、`Unicode` の読み書きに UTF-16 変換・メモリ管理を任せられる。読み出しは最初の NUL まで。第一候補。今回の環境では専用ウィンドウステーションの作成がアクセス拒否となり、実クリップボードを使った日本語・複数回貼り付けの比較は未確認。[クレートの API](https://docs.rs/clipboard-win/latest/clipboard_win/)・[既存の往復試験](../crates/laztty/src/host/clipboard_test.rs) |
| キー入力 | WezTerm と同じリビジョンの `termwiz` 0.24.0 で照合した。`KeyCode::encode` はキー解放で空列を返し、Win32 モードの ↑ も Xterm と同じバイト列になった。Ctrl+Space の CSI-u モードは NUL で、現行の `ESC [ 32 ; 5 u` と異なる。Win32 と Kitty の候補は同じリポジトリの `wezterm-input-types::KeyEvent`。VK・スキャンコード・繰り返し回数・UTF-16 の補助文字を含む ConPTY の入力を維持するには照合が必要。[現行入力](../crates/terminal-core/src/input.rs)・[termwiz](https://github.com/wezterm/wezterm/blob/e723cf5005098fde4ef05cf73d7f40d29d85ad5f/termwiz/src/input.rs)・[wezterm-input-types](https://github.com/wezterm/wezterm/tree/e723cf5005098fde4ef05cf73d7f40d29d85ad5f/wezterm-input-types) |
| 履歴検索 | 採用中の Alacritty 0.26.0 の `RegexSearch` で実グリッドを検索した。結合アクセント付き文字と `👩🏽‍💻` の完全一致は 0 件、不可視属性の `secret` は 1 件になった。現在の検索は表示文字列とセル座標を対応させるため、この差が検索対象・ハイライトに表れる。既定の大小文字の扱いも異なる。一括置換は見送る。[現行検索](../crates/terminal-core/src/search.rs)・[Alacritty の検索 API](https://docs.rs/alacritty_terminal/0.26.0/alacritty_terminal/term/struct.Term.html#method.search_next) |
| コマンドライン | `clap` の `trailing_var_arg` は子プロセスの引数を受け取れる。独自処理は端末用引数の次のウィンドウへの引き継ぎ、設定ファイルと CLI の優先順位、`--cwd` の扱いにも使われる。引数宣言とヘルプの置換候補で、これらの規則は引き続き端末側が持つ。優先度はフォント処理・監視・クリップボードの後。[clap の引数 API](https://docs.rs/clap/latest/clap/struct.Arg.html#method.trailing_var_arg)・[現在のパーサーと試験](../crates/laztty/src/options.rs) |

Nushell 0.114.1 を実際の ConPTY で起動し、同じ入力を両エンコーダーで送った。現行経路は `┌────┐🙂🙂🙂é𠮷👩🏽‍💻` をそのまま保存した。`termwiz::KeyCode::encode` の Win32 モードでは `🙂🙂🙂e𠮷👩🏽💻` になり、Shift+Enter でコマンドが即座に実行された。検索でも、現行経路は結合文字単体や絵文字列の一部からセル全体を選択できた。この挙動を要件に含める場合、両候補とも直接置き換えると機能が落ちる。

## TypeScript 設定

`swc_ts_fast_strip::operate` で型構文を除去し、TypeScript の設定モジュールを JavaScript に変換する。`rquickjs` は Windows MSVC 向けのバインディングで QuickJS-NG を組み込み、モジュールローダー、実行時間・メモリ・スタックの上限を設定できる。評価結果のデコードは既存の Serde 型と `serde_json` を使う。laztty 側には設定ディレクトリ内でのモジュール解決、設定 API、値の検証を残す。[SWC の変換 API](https://github.com/swc-project/swc/blob/main/crates/swc_ts_fast_strip/src/lib.rs)・[rquickjs の Runtime](https://docs.rs/rquickjs/0.15.0/rquickjs/struct.Runtime.html)・[実装](../crates/laztty/src/config/runtime.rs)

Oxc も TypeScript を変換できる。Rust から使う場合は、パース、変換、コード生成をつなぐ構成になる。V8 の組み込みはプリビルドの静的ライブラリか V8 自体のビルドが必要で、Deno CLI を子プロセスで起動する構成では別のランタイム実行ファイルが加わる。WebView2 はペイン内の HTML 表示を検証するために引き続き使う。[Oxc の変換](https://oxc.rs/docs/guide/usage/transformer)・[Rusty V8 のビルド](https://github.com/denoland/rusty_v8#binary-build)・[Deno の TypeScript 実行](https://docs.deno.com/runtime/fundamentals/typescript/)・[WebView2 統合](architecture.md)
