# Windows の端末描画

Rune の端末グリッドで本文と下部バーを描く。ウィンドウ、DX12 デバイス、DirectComposition のサーフェスは laztty が所有する。半透明の背景と WebView の前後に描く内容を同じウィンドウで合成し、ペインの表示位置とクリップを各レイヤーで共有する。[フレーム合成](../crates/terminal-render/src/frame_render.rs) · [端末グリッド](../crates/terminal-render/src/rune_grid.rs)

通常の文字入力とコピーモードの上下移動は、論理カーソルを先に更新し、描画位置を 40 ms で移す。コピーモードで表示端を越えたときはカーソルを端に保ち、履歴の文字と選択を同じ量だけスクロールする。ホイールを逆に回すと、その時点の表示位置から反転する。[カーソル補間](../crates/terminal-render/src/cursor_animation.rs) · [コピーモード](../crates/laztty/src/host/copy_mode.rs)

Windows の DX12 デバイスと DirectComposition の提示先は `rune-gpu` の DX12 バックエンドが担当する。Rune の端末グリッドはペイン内座標で描画し、スクロールや分割中は描画位置とクリップ領域を一緒に移動する。罫線やペインカードの独自 WGSL は `rune-wgsl` のランタイムコンパイラで DXBC に変換し、端末背景・画像と同じ描画パスに載せる。[デバイス初期化](../crates/terminal-render/src/gpu_surface.rs) · [合成サーフェス](../crates/terminal-render/src/composition_surface.rs)

## セルに沿う記号

罫線・ブロック・点字・モザイク記号は、対応する単一文字を `qwertty-term-sprite` で生成し、Rune の図形としてセル内に配置する。半ブロックや象限を奇数幅のセルに描く場合も、同じ境界を物理ピクセルに丸めるので、隣り合う部品の間に隙間ができない。通常の文字や結合文字はフォントの描画経路を通る。[記号とピクセル境界](../crates/terminal-render/src/rune_grid/symbols.rs)

文字の縁は Rune が求めたピクセルの被覆率で合成する。文字の下にはフォントのディセンダーと下側の行間の分を残し、セルの高さを保ったまま基準線を補正する。地域指示文字のペアとタグ付きの旗には、同梱の Noto Emoji サブセットを使う。[フォントと基準線](../crates/terminal-render/src/rune_font.rs) · [旗フォントの出典とライセンス](../tools/Noto-Emoji-LICENSE.txt)

## Rune 移行時の実測

RTX 4060・DX12、Cascadia Mono 12 pt・96 DPI、120 列 × 36 行、9 × 19 px セル、不透明度 0.4 で比較した。非表示ウィンドウで本文の描画開始から `present` が戻るまでを計時した。旧版、Rune、Rune、旧版の順で、各回 10 フレームのウォームアップ後に 100 フレームを測った。

| 変更内容 | Sugarloaf 中央値 / p95 | Rune 中央値 / p95 |
| --- | ---: | ---: |
| 1 セル | 0.52 / 0.70 ms | 2.31 / 2.90 ms |
| 1 行の 20 セル | 0.54 / 0.65 ms | 2.24 / 2.83 ms |
| 36 行の各 1 セル | 1.04 / 1.53 ms | 2.34 / 2.89 ms |

別のオフスクリーン試験では、36 行の更新を送信して GPU の完了を待つまでの中央値が 1.05 ms から 2.52 ms になった。読み戻しで両版が同じセルを更新したことを確認した。画面表示までの入力遅延は測定していない。

以下は移行前に取得した比較画像・計測結果。対象のレンダラーとフォントは各検証の条件に記載している。

## Sugarloaf 版の演算子リガチャ

同じ文字色・背景・書体属性・装飾が続く ASCII 記号だけをまとめて Swash に渡す。合字の選択はフォントの GSUB に任せ、演算子の置換表は持たない。各シェーピングクラスタを元の整数列に置き、結合した字形は拡大縮小せずに既存の GPU アトラスへ登録する。候補は最大 64 セル・1024 px までで、合字への置換がなければ従来の単独セル描画を使う。論理キャレットと部分選択の境界でも分けるため、点滅でカーソルの塗りが消えても文字形が交互に変わらない。異なる色の部分を一つの合字の色にまとめない。[境界と候補列](../crates/terminal-render/src/ligatures.rs)・[既存グリッドへの登録](https://github.com/cotrin8672/laztty/blob/abfb218/crates/terminal-render/src/sugar_grid.rs)

UDEV Gothic 35NFLG 11 pt・96 DPI、9×18 px、合成太字で、通常描画と同じ `SugarGrid` を DX12 テクスチャへ描いて読み戻した。ウィンドウ、画面撮影、入力操作は使っていない。`=>`・`!=`・`->`・`===` は WezTerm のシェーピング結果と同じ字形 ID 1610・1538・1507・1608 を使い、単独文字の描画とはそれぞれ 61・93・78・137 画素が異なった。キャレットと部分選択を置くと単独文字の画素へ一致し、境界を戻すとキャッシュされた合字へ戻った。色の境界と、同じ行にある E0B9・日本語・VS16 絵文字も照合した。これは GPU 描画先の検証であり、実ウィンドウの比較撮影ではない。[測定時の読み戻し試験](https://github.com/cotrin8672/laztty/blob/abfb218/crates/terminal-render/src/ligature_gpu.rs)・[記録](measurements/contextual-ligatures.json)

![上から =>、!=、->、===。左は Sugarloaf 版の合字、右はキャレット・部分選択時の単独文字。各組は原寸と4倍の最近傍拡大で、実 GPU の RGB 値を保持](images/contextual-ligatures.png)

```powershell
rtk cargo test --locked --release -p laztty-render --features gpu-audit contextual_operators_gpu_pixels_and_boundaries -- --ignored --nocapture --test-threads=1
```

`rio-grid` 0.5.32 の公開行描画 API でも UDEV の合字を生成できることは先行試験で確認した。ただし同 API はサイズを 15 px に丸め、現在の 14.6667 px の描画や部分色の扱いが変わるため、今回は既存の Swash と字形生成層をそのまま使った。通常文字、全角、E0B9、絵文字の経路は引き続き個別に処理する。

## 字形生成を Swash に移す前の検証記録

以下の比較画像・測定値は、それぞれの検証時点の実装で採取した。

Windows の Release ビルドで Rune の DX12 バックエンドが選んだアダプターは NVIDIA GeForce RTX 4060（PCI `10de:2882`、DX12）。同じ GPU 描画経路からピクセルを読み戻し、本文の文字・明示色・透明背景、下部バーの端、カーソルの色と幅を照合した。Cascadia Mono と UDEV Gothic の 24,293 件を通常・太字で描くグリフ検査も通過した。[GPU・グリフ検査](glyph-audit.md)

メイン画面にテストウィンドウを表示せずに確認できる。次のテストでは非表示 HWND の DirectComposition Visual への提示と、テクスチャからのピクセル読み戻しを行う。

```powershell
cargo test --locked --release -p laztty-render --lib --features gpu-audit -- --ignored --test-threads=1
```

当時はセルの幅・高さを DPI ごとに物理ピクセルに丸め、全角文字に隣り合う 2 セルを割り当てていた。半角のスラッシュとバックスラッシュは指定フォントの字形、主要な罫線と Powerline の三角形はセルの辺まで届く図形で描いていた。結合文字は基底文字と同じ DirectWrite レイアウトに入れていた。

通常起動と `--no-config` はどちらも UDEV Gothic 35NFLG 11 pt。指定書体がなければ Cascadia Mono、Consolas、Courier New の順で試す。`--font` と `--font-size` で変更できる。選んだフォントに私用領域の字形があればそれを使う。欠けている場合はインストール済みの Nerd Font を探す。半透明モードでは既定背景にだけ不透明度を適用し、ANSI で明示した背景・文字・カーソルを上に描く。

UDEV Gothic のセルを揃えた実ウィンドウの比較では、以前の描画で英文のベースラインが 1 px 上に、日本語が約 2 px 右にずれていた。ベースラインの丸めと全角セル内の開始位置、グレースケールのアンチエイリアスを見直した。[実ウィンドウの比較画像](images/wezterm-comparison.png)

### 太字の比較

この PC の個人設定で `wezterm ls-fonts` を実行すると、UDEV Gothic 35NFLG の太字には `Will synthesize bold` と表示される。laztty の同梱プロファイルでは DirectWrite が選んだファイルの通常字形を FreeType で太らせる。単色で正体の ASCII と全角の単一文字が対象。グリフを Direct2D のアルファマスクに保存し、端末が指定した文字色で描く。斜体・結合文字・セルから大きくはみ出す文字には従来の DirectWrite の描画を使う。`synthetic_bold = false` では DirectWrite が太字の書体を選ぶ。

UDEV Gothic 35NFLG 11 pt、96 DPI、9×18 px のセルで、実ウィンドウに同じ文字列を出力した。表は暗い背景上で、各ピクセルの輝度を前景と背景で正規化して合計した値の WezTerm 比。正の値は画面上の文字が占める量が多いことを表す。

| 太字の文字列 | 重ね描き | 輪郭から作る太字 |
| --- | ---: | ---: |
| `~/src/laztty` | +0.21% | −0.04% |
| 英字 A–Z、a–z | +0.79% | −0.05% |
| 数字と記号 | +0.90% | −0.05% |
| 漢字・ひらがな・カタカナ | −2.37% | −0.04% |
| 英字・日本語混在の診断メッセージ | +0.41% | −0.03% |
| 編集操作に使う漢字 | −2.69% | −0.04% |
| 小書き文字と長音を含むかな | −1.49% | −0.05% |

明るい背景でも7例を確認した。通常字の14個の切り出しは修正前後でピクセルが一致した。暗背景の和文混在列で画素ごとの輝度差の絶対値を平均すると、前景と背景の輝度差を1として 0.046918 から 0.000486 に減った。10 pt と14 pt でも和文3列のインク量の差は 0.06% 以内。14 pt の英字列では画素がセルをはみ出す文字に差が残り、インク量は −0.22% だった。`tools/compare_windows.py` は原点を揃えた実寸画像と測定結果の JSON を出力する。`--font-size 14` で比較サイズを変更できる。

![左が WezTerm、右が laztty。プロンプト、英字、数字、和文、混在する診断メッセージの太字を同じ倍率で比較](images/bold-comparison.png)

### プロンプトのアイコン

Nushell のプロンプトで使う Windows、フォルダー、GitHub、ブランチのアイコンを、UDEV Gothic 35NFLG 11 pt・96 DPI の実画面で比較した。WezTerm は隣に文字があっても同じ幅のアイコンを描く。laztty も行の背景を描いた後、アイコンを最大 2 セルの領域に描き、続く文字をその上に重ねる。PTY 上の文字幅と次の文字の開始位置は 1 列のまま。

通常の正体にも FreeType のグレースケールマスクを使う。DirectWrite が選んだフォントファイルとコレクション内の位置を使い、アイコンの輪郭をセルのベースラインから描く。正体の ASCII・全角の単一文字も同じ経路を通る。斜体、結合文字、フォントのフォールバック、カラー絵文字、割り当てた領域に収まらない字形は DirectWrite で組版する。

11 pt で白いアイコンの隣に赤背景の青い `X` を置き、単独の `X` と比べて色が変わったピクセル数を数えた。

| アイコン | WezTerm | 修正前 | 修正後 |
| --- | ---: | ---: | ---: |
| Windows | 26 | 23 | 26 |
| フォルダー | 39 | 37 | 39 |
| GitHub | 43 | 39 | 44 |
| ブランチ | 22 | 18 | 22 |

右隣が空白の条件も含めて、アイコンから隣のセルまでの RGB 値を比較した。2 セル内で絶対差を平均し、255 で割った値の最大は、8 例で 0.011055 から 0.000412 に縮まった。10 pt と14 pt でも最大はそれぞれ 0.000460、0.000305。どちらの端末も右隣が空白から文字に変わっても先頭セルは同じで、最終列のアイコンも同じ形でクリップされた。`tools/compare_windows.py` の `icon_mean_absolute_error` で再現できる。

本文では、11 pt の暗背景で英字列の正規化した平均輝度差が 0.012597 から 0.000320、日本語の列は 0.016178 から 0.000482 に縮まった。本文の数値は前景と背景の輝度差 216 を基準とする。

描画前にフレームで使う字形をテクスチャに登録し、描画中のテクスチャ更新を避ける。個人設定の 213 列×58 行で従来版と事前登録版を各6回測定した。1万行の出力開始から最終画面の表示までの中央値は 45.82 ms と 45.64 ms、キー入力から表示までは 16.57 ms と 16.55 ms だった。

![上が WezTerm、下が laztty。右隣が空白または X の場合を実画面から切り出し、2 倍に拡大](images/prompt-icons.png)

## 実際の端末での確認

リポジトリのルートから次を実行すると、Nushell が通常の標準出力に検査用の 5 行を書く。表示は 20 秒間保持される。

```powershell
cargo run --release -p laztty -- -- nu -n tools/check-glyphs.nu --hold
wezterm --skip-config start --always-new-process -- nu -n tools/check-glyphs.nu --hold
```

Windows 上で両方のウィンドウを撮影し、`A日本語B` の直後の罫線・Powerline・`END`、順序を逆にした行、半角と全角を空白なしでつないだ行を確認した。日本語の前後とも最後の文字まで表示された。キーボード入力は別の経路を通る。初期実装では Nushell に UTF-8 を直接送ると入力中の罫線・Powerline が消え、ファイルに保存した引数からも欠落した。同じ ConPTY に Win32 のキーイベント形式で送ると元の文字列を保存できた。WezTerm も ConPTY の要求に応じてこの形式を使う。[WezTerm の入力エンコーディング](https://wezterm.org/config/key-encoding.html)

## 出力が続くときの再描画

通常の PTY 出力はモニターの更新周期に合わせて再描画通知をまとめる。最初の更新とキー入力直後の応答はすぐに通知し、最後の更新は後続の出力がなくても表示する。ホストは通知を受けてウィンドウを無効化し、Windows がキーボード・マウス入力を処理できるよう、描画は `WM_PAINT` で行う。フリップ式の DXGI スワップチェーン経路では、最大フレーム遅延を 1 に設定して描画結果を合成に渡す。[実ウィンドウの遅延測定](validation.md#出力が続いている間のキー入力)

## 細い斜線 U+E0B9

Sugarloaf 版は UDEV Gothic 35NFLG の U+E0B9 をフォントから描いていた。FontLibrary・Swash への移行直後は、字形をセル全体に拡大して上下の余白を失っていた。輪郭・文字送り・ベースラインから配置を決めるように直し、96 DPI の通常字では 9×18 px のセルに上 2 px、下 1 px の余白があった。隣り合うセルへ同じ字形を置いた結果を GPU の出力でも照合した。現在はセルの辺まで届く Powerline の図形を使う。

![UDEV Gothic 35NFLG の細い斜線を旧版と修正版で比較。96 DPI と 144 DPI の通常字・太字を原寸と5倍で表示](images/sugarloaf-font-migration.png)

### 移行前に採取した WezTerm との比較

個人設定の WezTerm の実ウィンドウと、laztty の Sugarloaf 描画先から同じ文字を採取した。どちらも 11 pt・96 DPI・9×18 px のセルで、前景と背景に同じ RGB を指定した。WezTerm はこの文字をセルの上端から下端まで描き、最初の 3 行では明るい画素の列が 1 → 0 → 1 と動く。laztty は上に 3 px、下に 1 px の余白を残す。各端末で縦横に並べた 24 文字はすべて同じ形だった。

![左が WezTerm、右が Sugarloaf 版 laztty。原寸と整数倍の最近傍拡大](images/e0b9-comparison.png)

## 初期実装の Direct2D と Sugarloaf の描画試験

Windows x64 の Release ビルドを使用。96 DPI、9×19 px のセルを 120 列×36 行並べ、`A`、`/`、`\`、`─`、`日` を各行に 20 回繰り返した。各フレームは 3,600 字形。ウォームアップ 10 回の後、同じ画面を 100 回描き直した。2026-12-03 の単一ランの結果を示す。

| 測定した区間 | p50 | p95 |
| --- | ---: | ---: |
| Direct2D の背景消去から EndDraw の復帰まで | 5.703 ms | 9.240 ms |
| 同じフレームで垂直同期付き Present(1) が復帰するまで | 16.665 ms | 16.766 ms |
| Sugarloaf 0.5.32 の CPU バッファ消去と文字の合成 | 1.543 ms | 1.914 ms |

Direct2D は非表示の HWND に接続し、描画命令の投入を測った。GPU 処理は非同期で進む。Sugarloaf は Swash で Cascadia Mono と Yu Gothic の文字をラスタライズし、CPU グリッドのアトラスに登録した状態から、通常のメモリに合成した。Sugarloaf の GPU バックエンド、画面への転送、ウィンドウ合成はこの測定の対象外。表の値から両ホストの表示速度や入力遅延は比較できない。

実ピクセルも検査した。Direct2D の読み戻しでは `/` と `\` の傾きが逆であり、`日` と Powerline の三角形にインクがあり、三角形がセルの端に達した。不透明度 0.4 の既定背景のアルファ値は約 102/255 で、同じ RGB を明示指定した隣の背景は 255/255。Sugarloaf の出力バッファでは最初の `A / \ ─ 日` の各領域に順に 61、45、47、27、90 個の非黒ピクセルがあった。

```powershell
# Sugarloaf 比較用クレートを含む移行前のコミット abfb218 で実行する。
cargo run --release --manifest-path crates/terminal-render/trials/sugarloaf/Cargo.toml
```
