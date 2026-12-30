# Windows での開発ビルド

## 必要なツール

Rust stable の MSVC ツールチェーン、Visual Studio Build Tools の「C++ によるデスクトップ開発」と Windows SDK、Git、Zig 0.17.1 を用意する。`zig.exe` のあるディレクトリを `PATH` に追加し、ビルドするシェルで `zig version` が `0.17.1` を返すことを確認する。Windows x64 用の公式 ZIP の SHA-256 は `b03f477a1943673e02aca0f570e8030dffd536ce1f45cbc4d3326ec31159562e`。[Zig 公式ダウンロード](https://ziglang.org/download/)

端末処理は固定リビジョン `89a9fb1ff115026ec3c0c52953f9fe8ba520b96c` の `libghostty-rs` を使う。安全な Rust ラッパーを同梱し、配布ビルドと CI が適用する OSC 66 のネイティブ差分に型付きの API を追加している。`libghostty-vt-sys` は同じ上流リビジョンを使い、`pkg-config` で libghostty-vt 1.0.2（`573c4a21e02311ae87844af26b6a7a179f82858e`）の静的ライブラリを見つけるか、そのソースを Zig でビルドする。初回にソースからビルドする場合はネットワーク接続が必要になる。[固定版のビルドスクリプト](https://github.com/Uzaaft/libghostty-rs/blob/89a9fb1ff115026ec3c0c52953f9fe8ba520b96c/crates/libghostty-vt-sys/build.rs)

## 日常利用向けの実行ファイル

`uv run --script tools/build_windows.py` は PowerShell 7（`pwsh`）で固定版 Ghostty ソースを取得・検証し、Windows の Kitty Graphics 共有メモリ差分を適用する。Release ビルド後、実行ファイルのアーキテクチャに合わせて Microsoft 製の `conpty.dll` と `OpenConsole.exe` をコピーする。初回は公式 NuGet の固定バージョンを取得し、以後は SHA-256 が一致するローカルキャッシュを使う。出力先の exe はスクリプトの最終行で確認できる（既定は `target\windows-x64\daily\laztty.exe`）。別の場所に置く場合はライセンスを含む出力フォルダーごとコピーする。[Microsoft.Windows.Console.ConPTY](https://www.nuget.org/packages/Microsoft.Windows.Console.ConPTY/1.25.261109001)

WebView のデモには `laztty test webview` を使う。対話シェルから通常のウィンドウを開く場合は別プロセスで起動してプロンプトを返す。名前付きの `session new`、`session attach`、`session recover` でウィンドウを開く場合は、表示開始を待って終了コード 0 を返す。起動に失敗した場合は標準エラーに理由を出力し、非ゼロで終了する。Windows 11 24H2 以降では [consoleAllocationPolicy](https://learn.microsoft.com/en-us/windows/console/console-allocation-policy) により、エクスプローラーからの起動時にコンソールを作らない。それ以前の Windows では起動時にコンソールが一瞬表示されることがある。

実画面で Orzma v2 を確認するには、配布用の ConPTY と `laztty.exe` に対応する `cef/` 一式が必要になる。[Windows での確認](validation.md#orzma-v2-の検証)

### CEF のビルドと同梱

Windows x64 の通常ビルド、分離版の検証用 ZIP と公開候補は、先に [CEF ホスト](../crates/cef-host/Cargo.toml) を独立した Cargo ワークスペースでビルドする。CMake と Ninja を PATH に用意する。初回に `cef-dll-sys` が CEF の Windows x64 minimal SDK をダウンロードする。CEF を使う GUI を試すときは [日常ビルド](../tools/build_windows.py) か分離版の手順を使う。`--conpty-only` は既存バイナリに ConPTY だけを添える操作で、CEF は含まない。

[build_cef.py](../tools/build_cef.py) は `bootstrap.exe` を `cef/laztty-cef.exe`、ホスト DLL を `cef/laztty-cef.dll` として配置する。同じフォルダーに Chromium の DLL、データ、言語パック、[CEF のライセンス](https://github.com/chromiumembedded/cef/blob/8900448/LICENSE.txt)、[cef-rs のライセンス](https://github.com/tauri-apps/cef-rs/blob/6c4b3df07387a600a2dc77e0a8cf2f4c87cdcb46/LICENSE-MIT)、`CREDITS.html` が入る。SDK 更新時はファイル一覧とライセンスを再確認する。

ビルド中に `cef/` の全ファイルの相対パスと SHA-256 を一覧にし、`LAZTTY_CEF_MANIFEST` でそのパスをクライアントのビルドに渡す。分離版はこの一覧を埋め込んだクライアントを従来の 4 ファイルの一つとして署名対象に含める。配布先の JSON から CEF の検証値を取得することはない。公開候補では署名を確認後、ステージと ZIP の両方で CEF の全ファイルをクライアント内の一覧と照合する。

### 起動中のセッションを保った更新

分離版の配布 ZIP だけが `laztty-runtime.json` に `laztty.exe`・`conpty.dll`・`OpenConsole.exe`・`laztty-server.exe` の SHA-256 を記録する。単一 exe の開発ビルドは、サーバーを自分の exe からその場で起動する。世代を `%LOCALAPPDATA%\laztty\runtimes` に固定するのは分離版だけ。分離版では、Scoop の `current` が移っても、稼働中のサーバーは起動時と同じファイルを使い続ける。

ZIP は更新のたびに別のフォルダーに展開し、新しいフォルダーの `laztty.exe` を起動する。新しいセッションはその版で作られる。`session list` と `session recover --list` では以前の版も探し、既存のセッションの接続や復旧には対応する版のクライアントを起動する。切り戻すときは元のフォルダーの exe を起動する。保存形式の自動変換は行わない。

旧版のサーバーが終了し、互換クライアントや保存済みワークスペースからの参照もなくなると、別の版が一覧や接続先を調べる際にその版のコピーを回収する。昇格時、SSH 共有、単一 exe の開発用ビルドは、この版別起動の対象外。

### 分離版の配布検証（準備段階）

配布と CI の画面テストは分離版で行う。単一 exe は `cargo run` やカバレッジ計測に使う開発用ビルドで、配布しない。

分離版の開発・検証ビルドとして、[README の分離版コマンド](../README.md#開発と検証)（`uv run --script tools/build_split_fixture_windows.py --one-generation --out <出力先>`）で 1 世代の署名付きの分離版 ZIP（`laztty-windows-x64.zip` と `laztty.json`）を `<出力先>` に作れる。Cargo プロファイル `fixture` を使い、最適化は release と同じで、ワークスペースのクレートだけ debug assertion を有効にする。GUI とサーバーを別々の Cargo 呼び出しでビルドして同じ使い捨て公開鍵を組み込み、梱包時だけ対応する秘密鍵でマニフェストにシグネチャを付ける（秘密鍵は保存しない）。この開発・検証用 ZIP は公開リリースではない。

分離版では、最終処理後の 4 ファイルで [encode_runtime_manifest](../tools/package_windows.py) を作成する。UTF-8・末尾 LF 込みの原文を `laztty-runtime.json`、その原文に対する 64 バイトの Ed25519 シグネチャを `laztty-runtime.sig` とする。[両 exe 共通の検証処理](../crates/win-ipc/src/package.rs) は、ビルドに固定した公開鍵だけを受け付ける。鍵の移行中は新旧の公開鍵を同時に指定できる。配布用の検証鍵は [build.rs](../crates/laztty/src/session_pipe/build.rs) の `APPROVED_KEYS` に固定済みで、0.6.0 はこの鍵で出荷した。開発・テスト鍵を配布に使わない。

世代 ID は ASCII の `laztty-split-v1` と NUL に、`laztty.exe`、`conpty.dll`、`OpenConsole.exe`、`laztty-server.exe` の順で SHA-256 の生の 32 バイト値を連結し、全体を SHA-256 にかけた小文字の 16 進数。これは検索キーであり、起動時は固定したファイルと各役割のハッシュを別に照合する。検証失敗時に単一 exe 用の読み出しへ戻さない。

#### 2 本の起動と検証鍵

単独のクライアント（`--no-default-features --features client --bin laztty`）とサーバー（`--no-default-features --features server-bin --bin laztty-server`）は、別々の Cargo 呼び出しで作る。どちらも起動時にイメージ名と全ファイルを検証する。検証失敗を「旧版」とみなして起動し直すことはない。単一 exe の開発用ビルドにはこの切り替えを適用しない。

- **開発・テスト用**: `fixture` プロファイルの両方のビルドに、同じ一時 Ed25519 **公開鍵**を `LAZTTY_SPLIT_FIXTURE_PUBLIC_KEY`（小文字の 16 進数ちょうど 64 桁）で渡す。ビルド時にだけ読み取り、起動後の環境変数や同梱ファイルでは変更できない。開発・テスト鍵は配布用の許可リストと混ぜない。分離版の release ビルドへの指定はエラー。秘密鍵は実行ごとにメモリ上で使い捨てとし、成果物・ログ・リポジトリに含めない。
- **配布用**: [共通の公開鍵リスト](../crates/laztty/src/session_pipe/build.rs)の `APPROVED_KEYS` に本番の公開鍵を固定し、0.6.0 はこの鍵で出荷した。移行時は新旧両方を認識する版を旧鍵で先に公開し、その後に新鍵へ切り替える。旧鍵で検証する保存済み世代を使う間は旧鍵を保持する。漏えい時は移行期間を待たずに失効させ、未検証の旧世代を起動しない。

通常権限のローカル起動では既存のレジストリロックと世代リースを使う。単一 exe 版の保存先（`%LOCALAPPDATA%\laztty\runtimes\<laztty.exe の SHA-256>`）や旧版の片付け処理と混ざらないよう、分離版の保存先だけを `%LOCALAPPDATA%\laztty\runtimes\split-v1-<世代 ID>` とし、パイプと所有者情報には接頭辞を付けない。検証したファイルを保持したままサーバーを一時停止状態で生成して実行イメージを照合し、不一致なら再開しない。シェルの `LAZTTY_EXE` は同じ世代の GUI を指す。ローカルと SSH の双方で相手の役割も検証し、ログオン・整合性・Guest 制限・再開ジョブの親子関係は従来どおり検査する。

## Windows CI

開発時の検査と配布 ZIP の Scoop インストール試験は並行で実行する。公開は `main` の先頭に `vX.Y.Z` のタグを push して行う。[リリースのワークフロー](../.github/workflows/release.yml)が組み立て、承認付きの署名、Scoop の検査を経て公開する。手順は[分離版の手順](session-server/split-release.md)。[Windows ワークフロー](../.github/workflows/windows.yml)

Windows の Cargo 取得物は lockfile の外部依存（取得元・名前・版・チェックサム）単位で共有する。ビルド済み依存のキーは Cargo が解決した外部依存の機能、プロファイル、vendor の内容も含む。内部クレート名だけの変更はキーを変えない。ビルド済み依存はジョブの設定、Rust の版、固定したネイティブ依存ごとに分け、保存前にワークスペースの成果物を取り除く。PR とマージキューでは Cargo のキャッシュを復元し、対象のコミットで本体のビルドと検査を行う。Linux の Rust キャッシュも保存先を `dev` と `main` に絞り、PR ごとの重複を避ける。

`dev` への push と自動マージの後は [Windows ビルドキャッシュ](../.github/workflows/windows-build-cache.yml) が、`main` への push では Windows CI がビルド済み依存を保存する。別の作業ブランチに向けた子 PR も既定の `main` にあるキャッシュを参照できる。このため、週 2 回 `main` の取得物とビルド済み依存を確認し、不足分を補う。手動で補充するときは `Windows Cargo sources`、`Windows build cache` の順で対象ブランチを選んで実行する。PR の効果測定では、実行作成から必須の `check` が完了するまでを測り、再実行の有無と各ジョブのキャッシュ復元結果を併記する。

ネイティブ依存の指紋は固定版のソース、パッチ、Zig のビルドオプションから作るため、アクション定義のコメントやピンの更新ではキャッシュが無効にならない。固定版の Zig ZIP と Ghostty パッケージのアーカイブは展開前に毎回 SHA-256 を照合する。[共有キャッシュの準備](../.github/workflows/windows-cargo-sources.yml) · [共通のビルド準備](../.github/actions/windows-build/action.yml)

### Scoop bucket の更新

配布用 bucket は別リポジトリ [cotrin8672/laztty-packages](https://github.com/cotrin8672/laztty-packages) の `bucket/laztty.json` に置く。このリポジトリの [`packaging/scoop/laztty.json`](../packaging/scoop/laztty.json) はリリース用マニフェストの雛形で、Scoop 公式の `checkver`（`github`）と `autoupdate` を定義する。版・URL・ハッシュはリリースのたびに書き換えないので、古い版のままでよい。

正式版を公開すると、[リリースのワークフロー](../.github/workflows/release.yml)が [Scoop autoupdate ワークフロー](../.github/workflows/scoop-autoupdate.yml) を呼ぶ。固定版 Scoop の `bin/checkver.ps1 -App laztty -Dir target/packages/bucket -Update` で laztty-packages のマニフェストを更新し、公開物と照合してから laztty-packages の `main` に直接 push する。書き込みにはシークレット `PACKAGES_TOKEN`（laztty-packages だけに Contents の読み書きを許した fine-grained トークン）を使う。

手動で更新する場合は、GitHub Actions の `Scoop autoupdate` を手動実行する。

```powershell
gh workflow run scoop-autoupdate.yml --ref main
```

公開後に `scoop bucket add laztty https://github.com/cotrin8672/laztty-packages` と `scoop install laztty/laztty` で確認する。

## 開発時のコマンド

関数本体の編集後に型検査を短縮する実験手順は [Windows で Carnage Driver を試す](carnage.md) を参照。

型検査は `cargo check --locked -p laztty`、ウィンドウを起動して確認するときは `cargo run --locked -p laztty` を使う（分離版の 2 exe 構成を確認するときは上記の `--one-generation` で作った開発用 ZIP の展開先から起動する）。端末の挙動だけを変更した場合は `cargo test --locked -p laztty-core` で ConPTY と VT のテストを実行できる。Nushell、Neovim、bat をインストールした環境では `cargo test --locked -p laztty-core --test conpty -- --include-ignored` でシェルへの記号入力と貼り付け、エディターでの編集・終了、実際の CLI の色出力も確認できる。

Cargo から Windows の共有メモリ対応版をビルドするには、次の PowerShell 7 コマンドで配布版と同じソースを指定する。固定版の上流ソースから通常どおり Cargo でビルドした場合も、直接転送と明示的に有効にしたファイル・一時ファイル転送は利用できる。

```powershell
$native = & ./.github/actions/ghostty-vt/prepare-source.ps1 -Root ./target/ghostty-native
$env:GHOSTTY_SOURCE_DIR = $native.source
$env:GHOSTTY_ZIG_SYSTEM_DIR = $native.deps
$env:LAZTTY_REQUIRE_WINDOWS_KGP_SHM = '1'
cargo test --locked -p laztty-ghostty --lib native::graphics_conformance
```

静的ライブラリを事前にビルドする場合は、同じ差分を適用した固定版をインストールし、`GHOSTTY_SOURCE_DIR` を外して `PKG_CONFIG_PATH` にインストール先の `lib/pkgconfig` を設定する。`pkg-config --modversion libghostty-vt-static` で `1.0.2` を確認する。C ヘッダーとの ABI 照合は、同じインストール先の `include` を `LAZTTY_GHOSTTY_ABI_INCLUDE` に指定する。CI はこの手順で静的ライブラリをビルドし、固定アーカイブとソース差分の内容を含むキーで保存する。[CI のネイティブビルド](../.github/actions/ghostty-vt/action.yml)

開発ビルドでは外部クレートのデバッグ情報を省き、端末本体・レンダラー・コアのデバッグ情報とインクリメンタルコンパイルを有効にしている。外部クレート内部をデバッガでステップ実行するときは、ルートの Cargo.toml で `[profile.dev.package."*"]` の `debug` を一時的に `true` にすると、依存関係のデバッグ情報も生成される。

## 2026-12-03 の実測

Windows 11 Home build 26300、Ryzen 7 5700X（8 コア・16 スレッド）、メモリ 64 GiB、Rust 1.98.1、Cargo 1.98.1、ターゲット `x86_64-pc-windows-msvc`。Cargo の既定の並列度とリンカーを使用した。Lua 5.4 同梱、設定の再読み込み、複合絵文字の幅処理を含む端末本体を測定した。測定前後の Cargo.lock の SHA-256 は `b3441ae55ac74a3706b2f6443590e963c741d05a50fb2bf215b7024331e2aebf`。

| 開発プロファイル | 空の target から | 変更なし | ホスト編集から再リンクまで | target の合計 |
| --- | ---: | ---: | ---: | ---: |
| Cargo の既定値 | 26.50 秒 | 0.39 秒 | 2.09 秒 | 624.39 MiB |
| 外部クレートの `debug = false` | 23.30 秒 | 0.41 秒 | 2.19 秒 | 502.01 MiB |

同一ソースで実行順を「既定・変更・変更・既定」とした。各回で新しい target ディレクトリを作成し、依存パッケージは取得済みの Cargo キャッシュを使用した。計測対象は `cargo build --locked --offline -p laztty` のプロセス開始から終了まで。各ビルドの直後に変更なしで再実行し、続けて一時コピーの Win32 ホストの文字列を変えて 3 回再リンクした。表は 2 回の中央値。編集時は各回の 3 試行の中央値を集計した。容量は編集後の target 配下のファイル長の総計で、ハードリンクも各パスで数える。

クリーンビルドは 1 組目が 26.65 秒から 23.16 秒、2 組目が 26.35 秒から 23.44 秒だった。中央値で 3.20 秒（12.1%）短くなり、target も 122.38 MiB（19.6%）小さくなったため、この設定を開発用に採用した。ホストの編集・再リンクは 1 組目が 1.81 秒から 2.00 秒、2 組目が 2.37 秒から 2.38 秒だった。ソース編集時の待ち時間に改善は確認できなかった。

同日、Lua と複合絵文字の処理を追加する前には、同じ手順でクリーンビルドが 21.55 秒から 19.49 秒、編集・再リンクが 1.34 秒から 1.13 秒、target は 437.84 MiB から 334.68 MiB だった。依存関係とソースが変わると編集時の結果も変わる。

## 再測定

依存関係を変更した後や、リンカー・ツールチェーンを更新したときはリポジトリのルートで次を実行する。Python 3 の標準ライブラリだけを使う。4 回のビルドは順に実行され、一時ソースと各 target は計測後に削除される。

```powershell
cargo fetch --locked
python tools/bench_build.py --pairs 2
```

上記の計測機では Python の起動に `uv run --no-project --python 3.13 python -u tools/bench_build.py` を使った。試行数を増やすには `--pairs` を指定する。
