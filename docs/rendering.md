# Windows の端末描画

laztty は DirectWrite でセルの文字を組版し、Direct2D で描画する。D3D11 の BGRA スワップチェーンを DirectComposition の Visual に接続した。Windows の Acrylic を文字の下に置けること、既存の Windows フォントと日本語フォールバックを使えることが採用理由。

実際のスワップチェーンから取得したアダプターは NVIDIA GeForce RTX 4060（PCI `10de:2882`）。D3D11 ハードウェアデバイスの作成に成功し、DXGI のソフトウェアアダプターフラグは無効だった。端末のグリッドに描いた 24,293 件のピクセル検査、絵文字の例外、同じ試験を別の GPU で実行する手順を記録した。[GPU・グリフ検査](glyph-audit.md)

セルの幅・高さを DPI ごとに物理ピクセルに丸め、全角文字には隣り合う 2 セルを割り当てる。半角のスラッシュとバックスラッシュは指定フォントの字形を使う。主要な罫線と Powerline の三角形はセルの辺まで直接描く。結合文字は基底文字と同じ DirectWrite レイアウトに入る。隣のセルにまたがる合字には対応していない。

通常起動は UDEV Gothic 35NFLG 11 pt、最小構成の `--no-config` は Cascadia Mono 12 pt。指定書体がなければ Cascadia Mono、Consolas、Courier New の順で試す。`--font` と `--font-size` で変更できる。選んだフォントに私用領域の字形があればそれを使う。欠けている場合はインストール済みの Nerd Font を探す。半透明モードでは既定背景にだけ不透明度を適用し、ANSI で明示した背景・文字・カーソルを上に描く。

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

4 種類のアイコンの直後に `X` を置き、アイコンの先頭 1 セルの濃さを前景・背景の明度差で正規化した。WezTerm に対する比率は修正前の 68～78% から 99.7～101.4% になった。右が空白のときと `X` のときで各アイコンの先頭セルは完全に一致した。背景の異なる青い `X` を隣に置いた場合、青が完全に乗るピクセルは両端末とも失われず、文字の余白にアイコンが見える。画面最終列の Windows アイコンも同じ寸法だった。`tools/compare_windows.py` で再現できる。

![上が WezTerm、下が laztty。右隣が空白または X の場合を実画面から切り出し、2 倍に拡大](images/prompt-icons.png)

## 実際の端末での確認

リポジトリのルートから次を実行すると、Nushell が通常の標準出力に検査用の 5 行を書く。表示は 20 秒間保持される。

```powershell
cargo run --release -p laztty -- -- nu -n tools/check-glyphs.nu --hold
wezterm --skip-config start --always-new-process -- nu -n tools/check-glyphs.nu --hold
```

Windows 上で両方のウィンドウを撮影し、`A日本語B` の直後の罫線・Powerline・`END`、順序を逆にした行、半角と全角を空白なしでつないだ行を確認した。日本語の前後とも最後の文字まで表示された。キーボード入力は別の経路を通る。初期実装では Nushell に UTF-8 を直接送ると入力中の罫線・Powerline が消え、ファイルに保存した引数からも欠落した。同じ ConPTY に Win32 のキーイベント形式で送ると元の文字列を保存できた。WezTerm も ConPTY の要求に応じてこの形式を使う。[WezTerm の入力エンコーディング](https://wezterm.org/config/key-encoding.html)

## 出力が続くときの再描画

通常の PTY 出力はモニターの更新周期に合わせて再描画通知をまとめる。最初の更新とキー入力直後の応答はすぐに通知し、最後の更新は後続の出力がなくても表示する。ホストは通知を受けてウィンドウを無効化し、Windows がキーボード・マウス入力を処理できるよう、描画は `WM_PAINT` で行う。DirectComposition のフリップ式スワップチェーンは最大フレーム遅延を 1 に設定し、`Present(0)` で新しい絵を合成に渡す。[実ウィンドウの遅延測定](validation.md#出力が続いている間のキー入力)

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
cargo test --release -p laztty-render render_trial -- --ignored --nocapture
cargo run --release --manifest-path crates/terminal-render/trials/sugarloaf/Cargo.toml
```
