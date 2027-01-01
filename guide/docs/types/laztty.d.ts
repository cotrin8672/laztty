declare module "laztty" {
  /** `#RRGGBB` 形式の色文字列。 */
  export type Color = `#${string}`;

  /** ペインを移動・分割する方向。小文字だけで指定する。 */
  export type Direction = "left" | "right" | "up" | "down";

  /**
   * 不透明なアクション値。`action` の関数で生成し、`keymap.set` や `on` の戻り値として返す。
   */
  export interface Action {
    readonly __action: unique symbol;
  }

  /**
   * 設定を適用する。
   * 設定ファイルの評価中にだけ呼べる。複数回呼べる。同じ最上位項目は後の呼び出しで置き換わる。
   * 項目の省略と `undefined` は未指定で、`null` はエラーになる。
   * @param options 設定する項目。
   */
  export function config(options: Config): void;

  /**
   * アクションを実行する。
   * 設定ファイルの読み込み後にだけ呼べる。タイマーや `await` の後など、戻り値を返せない場所で使う。
   * 実行は呼び出しが終わった後、順番に行う。
   * @param action 実行するアクション。
   */
  export function run(action: Action): void;

  /**
   * イベントハンドラを登録する。
   * 設定ファイルの評価中にだけ呼べる。複数登録でき、戻り値を呼ぶとその登録だけを解除する。
   * ハンドラはアクションを返すとそれを実行し、`undefined` を返すと何もしない。`null` はエラーになる。
   * `async` 関数も渡せる。`async` 関数の中でアクションを実行するときは {@link run} を使う。実行時間の上限は `script.timeLimit`（既定 10 ms）。
   * @param name イベント名。
   * @param handler イベント受信時に呼ばれるハンドラ。
   * @returns 登録を解除する関数。
   */
  export function on<K extends keyof Events>(
    name: K,
    handler: (event: Events[K]) => Action | void | Promise<void>,
  ): () => void;

  /**
   * 外部コマンドをシェルを介さずに実行する。
   * 設定を開いているウィンドウごとに実行される。
   * `await` せずに放置しても端末は止まらない。
   * コマンドが見つからない場合と timeout を超えた場合は Promise が失敗する（reject）。
   * コマンドが 0 以外で終了しても失敗にはならず、code で分かる。
   * 同時実行は 8 件、待ち行列は 256 件まで。標準出力・標準エラーはそれぞれ 1 MiB を超えると失敗する。
   * @param command 実行ファイルと引数。先頭は実行ファイル。
   * @param options 実行オプション。
   * @returns 終了コードと標準出力・標準エラー出力。
   */
  export function exec(
    command: readonly string[],
    options?: {
      /** 作業フォルダー。 @defaultValue 未指定 */
      cwd?: string;
      /** 追加の環境変数（最大 256 件）。 @defaultValue 未指定 */
      env?: Readonly<Record<string, string>>;
      /** 標準入力へ渡す文字列（最大 1 MiB）。 @defaultValue 未指定 */
      stdin?: string;
      /** タイムアウト（ミリ秒）。範囲: 1 以上の整数。 @defaultValue 10000 */
      timeout?: number;
    },
  ): Promise<{ code: number; stdout: string; stderr: string }>;

  /** 端末出力の色方針。 */
  export type ColorOutput = "auto" | "always" | "never";

  /** ウィンドウの枠。 */
  export type WindowDecorations = "resize" | "title-resize";

  /** Windows の背景素材。 */
  export type SystemBackdrop = "acrylic" | "none";

  /** OSC 52 によるクリップボード読み取り方針。 */
  export type ClipboardReadPolicy = "ask" | "allow" | "deny";

  /** カーソルの形状。点滅は `cursor.blink` で指定する。 */
  export type CursorShape = "block" | "bar" | "underline";

  /** ANSI の 16 色。番号順に 0〜7 が通常色、8〜15 が高輝度色。 */
  export interface Palette16 {
    black: Color;
    red: Color;
    green: Color;
    yellow: Color;
    blue: Color;
    magenta: Color;
    cyan: Color;
    white: Color;
    brightBlack: Color;
    brightRed: Color;
    brightGreen: Color;
    brightYellow: Color;
    brightBlue: Color;
    brightMagenta: Color;
    brightCyan: Color;
    brightWhite: Color;
  }

  /**
   * 配色テーマ。端末の色と、laztty が描く分割線・選択などの色。
   * 1 色だけ変えるときはスプレッド構文で組み込みテーマを上書きする。
   * 色はすべて `#RRGGBB`（7 文字、16 進数 6 桁）。
   */
  export interface Theme {
    /** 表示名。laztty は使わない。 */
    name?: string;
    /**
     * 既定の文字色。
     * 反映: セッションで共有
     */
    foreground: Color;
    /**
     * 既定の背景色。
     * 反映: セッションで共有
     */
    background: Color;
    /**
     * ANSI の 16 色。
     * 反映: セッションで共有
     */
    palette: Palette16;
    /**
     * カーソル本体の色。
     * @defaultValue `foreground`
     * 反映: セッションで共有
     */
    cursor?: Color;
    /**
     * ブロックカーソルに重なる文字の色。
     * @defaultValue `background`
     * 反映: セッションで共有
     */
    cursorText?: Color;
    /**
     * カーソル輪郭の色。
     * @defaultValue `cursor`
     * 反映: セッションで共有
     */
    cursorBorder?: Color;
    /**
     * 選択範囲・検索強調の色。
     * @defaultValue 文字色は `foreground`、背景色は `palette.brightBlack`
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    selection?: { foreground?: Color; background: Color };
    /**
     * ペイン分割線の色。
     * @defaultValue `palette.brightBlack`
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    split?: Color;
    /**
     * Acrylic のアクティブペインの光彩色。
     * @defaultValue `#8edbb4`
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    paneFocusGlow?: Color;
    /**
     * Leader 待機中と IME 変換中のカーソル色。
     * @defaultValue `palette.yellow`
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    composeCursor?: Color;
    /**
     * 256 色のうち 16〜255 番の決め方。
     * `"xterm"` は標準の 6×6×6 の色と灰色。`"generate"` は 16 色と文字色・背景色から補間し、
     * 256 色を使うプログラムの色もテーマに合わせる。
     * @defaultValue `"xterm"`
     * 反映: セッションで共有
     */
    extended?: "xterm" | "generate";
  }

  /** ランチャーや新規タブ・ウィンドウで起動するコマンド。 */
  export interface LaunchCommand {
    /**
     * 実行ファイルと引数。先頭の要素は空白だけにできず、空配列も不可。
     * 範囲: 空でない readonly string[]
     * @defaultValue なし（必須）
     */
    args: readonly string[];
    /**
     * 起動時の作業フォルダー。
     * @defaultValue 未指定
     */
    cwd?: string;
    /**
     * ランチャーに表示する名前。
     * @defaultValue 未指定
     */
    label?: string;
    ssh?: never;
  }

  /** SSH プロファイルで開く対象。 */
  export interface SshTarget {
    /**
     * `~/.ssh/config` の Host 名（半角英数字・`.`・`_`・`-`、先頭は `-` 以外）。
     */
    ssh: string;
    args?: never;
    cwd?: never;
    label?: never;
  }

  /** アプリの再開候補を確認したときの入力。 */
  export interface ResumeCandidate {
    /** 確認済みの実行ファイルの絶対パス。 */
    readonly executable: string;
    /** ペインの所有者。 */
    readonly owner: "shell" | "root";
    /** 作業フォルダー。 */
    readonly cwd: string;
    /** argv[0] を先頭に含む、申告された引数列。 */
    readonly argv: readonly string[];
  }

  /**
   * 再開関数の戻り値。
   * `"auto"` は確認なしで再開する。ただし `resume: "auto"` と同じ条件（正常終了時の保存、
   * 所有者と実行ファイルの確認）を満たさない候補は確認画面を出す。
   * `"skip"` は通常のシェルを開いて候補を捨てる。それ以外は確認画面を出す。
   */
  export type ResumeDecision = "auto" | "ask" | "skip";

  export interface LinkClick {
    /** 検証された URL (HTTP(S) またはローカル file URI)。 */
    readonly url: string;
    /** クリックされたペインの ID。 */
    readonly paneId: number;
    /** file URI の場合だけ、デコード済みの絶対 Windows パス。 */
    readonly path?: string;
  }

  /** 設定のルート。 */
  export interface Config {
    /**
     * リンクを端末側でクリックしたときの同期ハンドラ。
     * `"default"` を返すと既定のアプリで開く。`"handled"` または
     * 戻り値なしの場合は既定動作を行わない。未指定時は既定のアプリで開く。
     */
    openLink?: (link: LinkClick) => "default" | "handled" | void;
    /**
     * シェル・起動コマンド・再開の設定。
     * @defaultValue 各項目の既定値
     * 反映: 項目により異なる（各項目を参照）
     */
    shell?: {
      /**
       * 既定の実行ファイルと引数。
       * @defaultValue `["nu"]`（見つからない場合は `%COMSPEC%`、未設定時は `cmd.exe`）
       * 範囲: readonly string[]（先頭の要素は空白だけにできない実行ファイル名またはパス）
       * 反映: セッションで共有し、新しいペインから
       */
      program?: readonly string[];
      /**
       * ローカルペインの子プロセスに追加または上書きする環境変数。
       * 端末の識別・TERM・COLORTERM・NO_COLOR などは上書きできない。明示的な SSH ペインには適用しない。
       * @defaultValue {}
       * 範囲: 256 項目まで、名前・値の合計 64 KiB まで、Windows で名前の大文字小文字を区別しない
       * 反映: ホストの設定。新しいローカルペインから
       */
      env?: Readonly<Record<string, string>>;
      /**
       * 端末出力の色方針。
       * @defaultValue `"always"`
       * 範囲: `"auto"` | `"always"` | `"never"`
       * 反映: セッションで共有し、新しいペインから
       */
      colorOutput?: ColorOutput;
      /**
       * `showLauncher()` の起動候補。
       * @defaultValue `[]`
       * 範囲: readonly LaunchCommand[]
       * 反映: 各ウィンドウの起動・再読み込み時に `showLauncher()` に反映
       */
      launchMenu?: readonly LaunchCommand[];
      /**
       * アプリの再開候補の保存と復旧時の扱い。
       * `"off"` で復旧すると保存済みの再開候補は失効する。
       * 関数を実行するのは `session recover` を起動したウィンドウだけ。
       * 関数は 1 回 `script.timeLimit`（既定 10 ms）以内に戻り値を返し、Promise を返せない。
       * `"auto"` は、正常終了時に保存され、所有者と実行ファイルを確認できた候補を確認なしで再開する。
       * 強制終了後などの候補は確認画面を出す。
       * @defaultValue `"off"`
       * 範囲: `"off"` | `"ask"` | `"auto"` | ((candidate: ResumeCandidate) => ResumeDecision)
       * 反映: 通常権限のローカルセッションの作成時・復旧時
       */
      resume?:
        | "off"
        | "ask"
        | "auto"
        | ((candidate: ResumeCandidate) => ResumeDecision);
    };

    /**
     * フォントの設定。
     * @defaultValue 各項目の既定値
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    font?: {
      /**
       * フォントファミリー。
       * @defaultValue `"UDEV Gothic 35NFLG"`
       * 範囲: 空白以外の文字を含む文字列
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      family?: string;
      /**
       * フォントサイズ（ポイント）。
       * @defaultValue 11
       * 範囲: 0 < pt <= 256
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      size?: number;
      /**
       * ズーム倍率。
       * @defaultValue 1.1
       * 範囲: 1.01〜2
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      zoomFactor?: number;
      /**
       * 合成太字。
       * @defaultValue true
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      syntheticBold?: boolean;
      /**
       * 演算子の合字を使うか。無効にしても結合文字・絵文字の描画は変えない。
       * @defaultValue true
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      ligatures?: boolean;
    };

    /**
     * ウィンドウの寸法・枠・背景・タイトルバーの設定。
     * @defaultValue 各項目の既定値
     * 反映: 項目により異なる（各項目を参照）
     */
    window?: {
      /**
       * 初期列数。
       * @defaultValue 80
       * 範囲: 整数 2〜32767
       * 反映: 起動時のみ
       */
      cols?: number;
      /**
       * 初期行数。
       * @defaultValue 25
       * 範囲: 整数 1〜32767
       * 反映: 起動時のみ
       */
      rows?: number;
      /**
       * 最大化して起動するか。
       * @defaultValue true
       * 反映: 起動時のみ
       */
      startMaximized?: boolean;
      /**
       * 分割・カーソル・履歴スクロール・タイトルバーのアニメーション。
       * "system" は Windows の設定に従う。"off" は laztty だけ無効にする。
       * @defaultValue "system"
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      motion?: "system" | "off";
      /**
       * ウィンドウ枠。
       * @defaultValue `"resize"`
       * 範囲: `"resize"` | `"title-resize"`
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      decorations?: WindowDecorations;
      /**
       * Windows の背景素材。
       * DWM 非対応環境では不透明表示にフォールバックする。
       * @defaultValue `"acrylic"`
       * 範囲: `"acrylic"` | `"none"`
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      backdrop?: SystemBackdrop;
      /**
       * 既定背景の不透明度。
       * `"none"` で 1 未満にすると透過背景になる。
       * @defaultValue `"acrylic"` で 0、`"none"` で 1
       * 範囲: 0〜1
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      opacity?: number;
      /**
       * `toggleBackdrop()` で透過へ切り替えたときの不透明度。
       * @defaultValue 0.7
       * 範囲: 0〜1
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      toggleOpacity?: number;
      /**
       * 上端に開くタイトルバーの配色。
       * @defaultValue 各項目の既定値
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      titleBar?: {
        /**
         * ホバータイトルバーの背景基準色。
         * @defaultValue `#181825`
         * 範囲: `#RRGGBB`（7 文字、16 進数 6 桁）
         * 反映: 各ウィンドウの起動・再読み込み時
         */
        background?: Color;
        /**
         * ウィンドウボタンのホバー背景色。
         * @defaultValue `#313244`
         * 範囲: `#RRGGBB`（7 文字、16 進数 6 桁）
         * 反映: 各ウィンドウの起動・再読み込み時
         */
        surface?: Color;
        /**
         * ウィンドウボタンのアクセント色。
         * @defaultValue `#89b4fa`
         * 範囲: `#RRGGBB`（7 文字、16 進数 6 桁）
         * 反映: 各ウィンドウの起動・再読み込み時
         */
        accent?: Color;
      };
    };

    /**
     * 配色テーマ。テーマ 1 つか、Windows のアプリモード（ライト/ダーク）で切り替える組。
     * 組のときは、アプリモードを変えると開いているウィンドウも切り替わる。
     * @defaultValue `{ light: lazttyLight, dark: lazttyDark }`（`laztty/themes`）
     * 反映: 項目により異なる（{@link Theme} の各項目を参照）
     */
    theme?: Theme | { light: Theme; dark: Theme };

    /**
     * カーソルの設定。
     * @defaultValue 各項目の既定値
     * 反映: 項目により異なる（各項目を参照）
     */
    cursor?: {
      /**
       * カーソルの形状。
       * @defaultValue `"block"`
       * 範囲: `"block"` | `"bar"` | `"underline"`
       * 反映: セッション作成・復旧時と共有設定の再読み込み時
       */
      style?: CursorShape;
      /**
       * カーソルを点滅させるか。
       * @defaultValue true
       * 反映: セッション作成・復旧時と共有設定の再読み込み時
       */
      blink?: boolean;
      /**
       * カーソル点滅の間隔（ミリ秒）。
       * @defaultValue 500
       * 範囲: 1 以上の整数（0 不可）
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      blinkInterval?: number;
      /**
       * 長距離のカーソル移動で即座に着地し、短い残像を表示する。
       * @defaultValue false
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      jumpTrail?: boolean;
    };

    /**
     * クリップボードの設定。
     * @defaultValue 各項目の既定値
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    clipboard?: {
      /**
       * OSC 52 によるクリップボード読み取り方針。
       * フォーカス中ウィンドウの選択中ペインのみ対象。
       * @defaultValue `"ask"`
       * 範囲: `"ask"` | `"allow"` | `"deny"`
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      read?: ClipboardReadPolicy;
      /**
       * OSC 52 による書き込み方針。手動コピーや Kitty のクリップボードプロトコルとは別。
       * @defaultValue "allow"
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      write?: "allow" | "deny";
      /**
       * マウスで選択範囲を確定したときにコピーするか。
       * false では範囲を保持し、手動コピーに任せる。
       * @defaultValue true
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      copyOnSelect?: boolean;
    };

    /**
     * マウス入力の設定。
     * @defaultValue 各項目の既定値
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    mouse?: {
      /**
       * マウス報告有効時に修飾なしの左以外ボタンを端末へ送るか。
       * @defaultValue false
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      reportUnmodifiedAuxiliaryButtons?: boolean;
      /**
       * 通常の履歴でホイール 1 目盛りにつき移動する行数。
       * タッチパッドのピクセル入力、アプリへのマウス報告、ズームは変えない。
       * @defaultValue 3
       * 範囲: 整数 1〜100
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      wheelScrollLines?: number;
    };

    /** 履歴の設定。ホストの再読み込み後、新しいペインから反映。 */
    history?: {
      /**
       * 1 ペインの履歴の物理行数の目安。端末エンジンのページ粒度で多少超過する。
       * 大きくすると履歴のメモリ使用量が増える。
       * @defaultValue 10000
       * 範囲: 整数 1〜1000000
       */
      lines?: number;
    };

    /** マウスの単語選択の設定。ホストの再読み込み後、新しいペインから反映。 */
    selection?: {
      /**
       * ダブルクリック等で単語を選択するときの区切り文字。
       * 省略すると端末エンジンの既定を使用する。
       * @defaultValue 未指定
       * 範囲: NUL を含まない 1〜256 Unicode 文字
       */
      wordSeparators?: string;
    };

    /**
     * Kitty Graphics の設定。
     * @defaultValue 各項目の既定値
     * 反映: セッションで共有し、新しいペインから
     */
    images?: {
      /**
       * ローカルファイル・共有メモリ転送の許可。
       * `--ssh` や SSH 起動アクションで開いたペインでは常に無効。
       * @defaultValue false
       * 反映: セッションで共有し、新しいペインから
       */
      allowLocalMedia?: boolean;
      /**
       * 通常画面・代替画面ごとの画像保存上限（MiB）。
       * @defaultValue 64
       * 範囲: 整数 1〜256
       * 反映: セッションで共有し、新しいペインから
       */
      storageMiB?: number;
    };

    /**
     * 左サイドバーの設定。省略するとサイドバーなしで余白も取らない。
     * @defaultValue 未指定（サイドバーなし、余白も取らない）
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    sidebar?: Sidebar;

    /**
     * スクリプトの実行制限。
     * @defaultValue 各項目の既定値
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    script?: {
      /**
       * 設定の読み込みと各コールバック（キー関数・イベント・タイマー・サイドバーの描画・再開関数）に使う CPU 時間の上限（ミリ秒）。
       * 長くすると、その間は画面と入力が止まる。
       * @defaultValue 10
       * 範囲: 整数 5〜1000
       * 反映: 各ウィンドウの起動・再読み込み時
       */
      timeLimit?: number;
    };
  }

  /**
   * 左サイドバーの定義。
   */
  export interface Sidebar {
    /**
     * サイドバーの幅（端末のセル数）。表示時は最小 8 列で、端末に 40 列を残せない幅では隠れる。
     * @defaultValue 24
     * 範囲: 整数 8〜65535
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    width?: number;
    /**
     * サイドバーの内容を返す関数。
     * `tabs`・`panes`・`session`・`window` の状態が変わったとき、およびタイマー・exec・onPress・onHover・イベントの処理が終わったときに描き直す。
     * @defaultValue なし（必須）
     * @returns サイドバーに描画する UI ノード。
     */
    render: () => UiNode;
  }

  /** アクションを生成する関数。 */
  export interface Actions {
    /** ランチャーを開く。 */
    showLauncher(): Action;
    /**
     * 新しいタブを開く。
     * 省略すると既定シェル、`LaunchCommand` なら指定コマンド、`{ ssh }` なら SSH プロファイルで開く。
     * @param command 起動するコマンドまたは SSH プロファイル。省略時は既定シェル。
     */
    newTab(command?: LaunchCommand | SshTarget): Action;
    /**
     * 新しいウィンドウを開く。
     * 省略すると既定シェル、`LaunchCommand` なら指定コマンド、`{ ssh }` なら SSH プロファイルで開く。
     * @param command 起動するコマンドまたは SSH プロファイル。省略時は既定シェル。
     */
    newWindow(command?: LaunchCommand | SshTarget): Action;
    /**
     * ペインを指定方向へ分割する。
     * @param direction 分割する方向。
     */
    splitPane(direction: Direction): Action;
    /**
     * 指定方向の隣接ペインへ移動する。
     * @param direction 移動する方向。
     */
    focusPane(direction: Direction): Action;
    /**
     * ペイン境界をセル単位で調整する。
     * @param direction 調整する方向。
     * @param cells 変更するセル数（範囲: 1〜65535）。
     */
    resizePane(direction: Direction, cells: number): Action;
    /**
     * このウィンドウのサイドバー幅を列単位で変える。
     * @param columns 変更する列数（範囲: 0 以外の -32768〜32767、正で広げる）。
     */
    resizeSidebar(columns: number): Action;
    /** 設定済みのサイドバーを直前の幅で開く。 */
    openSidebar(): Action;
    /** このウィンドウのサイドバーを閉じる。 */
    closeSidebar(): Action;
    /** このウィンドウのサイドバーの開閉を切り替える。 */
    toggleSidebar(): Action;
    /**
     * 相対位置でタブを切り替える。
     * @param offset 現在のタブからの相対位置。負数で前のタブ。
     */
    activateTabRelative(offset: number): Action;
    /**
     * 番号でタブを選択する。
     * @param index タブ番号（0 始まり、負数は末尾基準で先頭 0 に丸める）。
     */
    activateTab(index: number): Action;
    /**
     * 現在のペインを閉じる。
     * @param options 確認の設定。
     */
    closePane(options?: {
      /** 閉じる前に確認するか。 @defaultValue true */
      confirm?: boolean;
    }): Action;
    /**
     * 現在のタブを閉じる。
     * @param options 確認の設定。
     */
    closeTab(options?: {
      /** 閉じる前に確認するか。 @defaultValue true */
      confirm?: boolean;
    }): Action;
    /** 履歴検索を開く。 */
    search(): Action;
    /** スクロール履歴を消去する。 */
    clearScrollback(): Action;
    /**
     * プロンプト単位で移動する。
     * @param n 移動量（範囲: -32768〜32767、負数で上）。
     */
    scrollPrompts(n: number): Action;
    /**
     * ページ単位で移動する。
     * @param n 移動量（範囲: -32768〜32767、負数で上）。
     */
    scrollPages(n: number): Action;
    /**
     * 行単位で移動する。
     * @param n 移動量（範囲: -32768〜32767、負数で上）。
     */
    scrollLines(n: number): Action;
    /** コピーモードを開始する。 */
    copyMode(): Action;
    /** 選択範囲をコピーする。 */
    copy(): Action;
    /** クリップボードから貼り付ける。 */
    paste(): Action;
    /** 選択範囲があればコピー、なければ割り込み。 */
    copyOrInterrupt(): Action;
    /**
     * 文字列をペインへ送信する。
     * @param text 送信する文字列。
     */
    sendText(text: string): Action;
    /** コマンドパレットを開く。 */
    commandPalette(): Action;
    /**
     * キーテーブルを有効化する。
     * @param name キーテーブル名。
     * @param options 有効化の設定。
     */
    activateKeyTable(
      name: string,
      options?: {
        /** 1 回のキー操作で解除するか。 @defaultValue true */
        oneShot?: boolean;
      },
    ): Action;
    /** 有効なキーテーブルを 1 段解除する。 */
    popKeyTable(): Action;
    /** 設定ファイルを強制再読み込みする。 */
    reloadConfig(): Action;
    /** WebView から端末へフォーカスを戻す。 */
    releaseWebviewFocus(): Action;
    /** ウィンドウを最小化する。 */
    minimizeWindow(): Action;
    /** ウィンドウの最大化を切り替える。 */
    toggleMaximizeWindow(): Action;
    /** 全画面表示を切り替える。 */
    toggleFullScreen(): Action;
    /** Acrylic 背景と透過背景を切り替える。 */
    toggleBackdrop(): Action;
    /** フォントサイズを 1 段階拡大する。 */
    increaseFontSize(): Action;
    /** フォントサイズを 1 段階縮小する。 */
    decreaseFontSize(): Action;
    /** フォントのズームを元に戻す。 */
    resetFontSize(): Action;
    /**
     * ウィンドウのカーソル色を `#RRGGBB` で一時上書きする。
     * 省略すると解除する。
     * @param color 上書きする色。
     */
    setCursorColor(color?: Color): Action;
  }

  /** アクション生成関数の集合。 */
  export const action: Actions;

  /**
   * キー入力時に呼ばれるハンドラ。
   * アクションを返すと実行し、`"pass"` を返すとキーをペインへ送る。
   * `undefined` を返すとキーを消費する。`null` はエラーになる。Promise は返せない。実行時間の上限は `script.timeLimit`（既定 10 ms）。
   */
  export type KeyHandler = (event: { pane: Pane }) => Action | "pass" | void;

  /** キー割り当てのオプション。 */
  export interface KeymapOptions {
    /** コマンドパレットに表示する説明。 */
    desc?: string;
    /**
     * 同じモードとキーに既存の割り当てがあればエラーにするか。
     * @defaultValue false
     */
    unique?: boolean;
    /**
     * キー列が続くのを待たずに確定するか。
     * @defaultValue false
     */
    nowait?: boolean;
  }

  /** 登録されたキー割り当て 1 件。 */
  export interface KeyBinding {
    /** 割り当てのモード。`"n"` は通常の割り当て、それ以外は名前付きキーテーブル。 */
    readonly mode: string;
    /** 左辺のキー列。 */
    readonly lhs: string;
    /** 右辺。文字列はリテラルではなくキー列。 */
    readonly rhs: Action | string | KeyHandler;
    /** コマンドパレットに表示する説明。 */
    readonly desc?: string;
    /** キー列が続くのを待たずに確定するか。 */
    readonly nowait?: boolean;
  }

  /** キーマップ API。 */
  export interface Keymap {
    /** `<leader>` の展開先（既定はバックスラッシュ 1 文字）。1 打鍵だけ指定できる。割り当て定義より先に設定する。 */
    leader: string;
    /** 次の打鍵を待つ時間（ミリ秒、既定は 1000）。範囲: 整数 0〜4294967295。 */
    timeout: number;
    /**
     * キー列にアクション・関数・送信用のキー列を割り当てる。
     * 設定ファイルの評価中にだけ呼べる。
     * @param mode `"n"`・`""` は通常の割り当て。それ以外は名前付きキーテーブル。`i`・`v`・`x`・`s`・`o`・`t`・`c` は使えない。
     * @param lhs 左辺のキー列。
     * @param rhs アクション・ハンドラ・送信用のキー列（文字列はリテラルではなくキー列）。
     * @param opts 割り当てのオプション。
     */
    set(
      mode: string | readonly string[],
      lhs: string,
      rhs: Action | string | KeyHandler,
      opts?: KeymapOptions,
    ): void;
    /**
     * 同じモードの割り当てを取り除く。
     * 設定ファイルの評価中にだけ呼べる。
     * @param mode `"n"`・`""` は通常の割り当て。それ以外は名前付きキーテーブル。
     * @param lhs 左辺のキー列。
     */
    del(mode: string | readonly string[], lhs: string): void;
    /**
     * 登録されているキー割り当てを返す。
     * @param mode モード。省略すると全モード。
     * @returns キー割り当ての一覧。
     */
    list(mode?: string | readonly string[]): readonly KeyBinding[];
  }

  /** キーマップ API の実体。 */
  export const keymap: Keymap;

  /** タブの進捗表示（OSC 9;4 など）。 */
  export interface Progress {
    /** 進捗の状態。 */
    readonly state: "normal" | "error" | "indeterminate" | "paused";
    /** 進捗の割合（0〜100）。割合が分からないときは無い。 */
    readonly percent?: number;
  }

  /**
   * タブの状態。
   * `title`・`cwd`・`program`・`sshHost`・`status`・`progress` は選択中のペインの値。
   */
  export interface Tab {
    /** タブの ID。 */
    readonly id: number;
    /** タブの番号（0 始まり）。`action.activateTab()` に渡せる。 */
    readonly index: number;
    /** アクティブなタブか。 */
    readonly active: boolean;
    /** 選択中のペインのタイトル。 */
    readonly title: string;
    /** 選択中のペインの作業フォルダー。 */
    readonly cwd: string;
    /** 選択中のペインの実行プログラム。 */
    readonly program: string;
    /** SSH 接続先のホスト名（SSH ペインのとき）。 */
    readonly sshHost?: string;
    /** プログラムが OSC 7501 で知らせた状態の表示用文字列。値の形式は決まっていないので、条件判定には使わない。 */
    readonly status?: string;
    /** 選択中のペインの進捗。 */
    readonly progress?: Progress;
    /** このタブをアクティブにする。 */
    activate(): void;
    /**
     * このタブを閉じる。
     * @param options 確認の設定。
     */
    close(options?: {
      /** 閉じる前に確認するか。 @defaultValue true */
      confirm?: boolean;
    }): void;
  }

  /**
   * ペインの状態。
   */
  export interface Pane {
    /** ペインの ID。 */
    readonly id: number;
    /** ペインのタイトル。 */
    readonly title: string;
    /** 作業フォルダー。 */
    readonly cwd: string;
    /** 実行プログラム。 */
    readonly program: string;
    /** SSH 接続先のホスト名（SSH ペインのとき）。 */
    readonly sshHost?: string;
    /** ペインのユーザー変数（OSC 1337;SetUserVar で設定された値）。 */
    readonly userVars: Readonly<Record<string, string>>;
  }

  /** タブ状態の取得 API。 */
  export interface TabsApi {
    /**
     * 全タブの状態を同期で返す。
     * @returns タブの一覧。
     */
    list(): readonly Tab[];
    /**
     * アクティブなタブを同期で返す。
     * @returns アクティブなタブ。なければ `undefined`。
     */
    active(): Tab | undefined;
  }

  /** ペイン状態の取得 API。 */
  export interface PanesApi {
    /**
     * アクティブなペインを同期で返す。
     * @returns アクティブなペイン。なければ `undefined`。
     */
    active(): Pane | undefined;
  }

  /** セッションの状態。 */
  export interface SessionState {
    /** セッション名。 */
    readonly name: string;
  }

  /** ウィンドウの状態。 */
  export interface WindowState {
    /** このウィンドウにフォーカスがあるか。 */
    readonly focused: boolean;
    /** 端末の列数。 */
    readonly cols: number;
    /** 端末の行数。 */
    readonly rows: number;
  }

  /**
   * タブ状態の取得 API。各ウィンドウが持つ値を同期で返す。
   */
  export const tabs: TabsApi;

  /**
   * ペイン状態の取得 API。各ウィンドウが持つ値を同期で返す。
   */
  export const panes: PanesApi;

  /**
   * セッションの状態。各ウィンドウが持つ値を同期で返す。
   */
  export const session: SessionState;

  /**
   * ウィンドウの状態。各ウィンドウが持つ値を同期で返す。
   */
  export const window: WindowState;

  /**
   * イベント名とイベント内容の対応。
   * `commandFinished` と `userVarChanged` は、フォーカス中のウィンドウで選択中のペインだけが対象。
   */
  export interface Events {
    /** コマンドの終了通知。フォーカス中のウィンドウで選択中のペインだけが対象。 */
    readonly commandFinished: { pane: Pane; exitCode: number };
    /** ユーザー変数の変更通知。フォーカス中のウィンドウで選択中のペインだけが対象。 */
    readonly userVarChanged: { pane: Pane; name: string; value: string };
    /** タブの一覧が変わったとき。 */
    readonly tabsChanged: { tabs: readonly Tab[] };
    /** フォーカスの状態が変わったとき。 */
    readonly focusChanged: { focused: boolean };
  }
  /**
   * 不透明な UI ノード。JSX 要素の型でもある。
   */
  export type UiNode = { readonly __uiNode: unique symbol };

  /**
   * 子要素として渡せる値。
   */
  export type UiChild = UiNode | string | number | false | null | undefined;

  /**
   * 子要素の並び。
   */
  export type UiChildren = UiChild | readonly UiChildren[];

  /**
   * すべての UI 要素に共通する props。
   */
  export interface BoxProps {
    /** 要素を識別するキー。 */
    key?: string | number;
    /** 幅（論理ピクセル、`"full"`、または `"50%"` のようなパーセント）。 */
    w?: number | "full" | `${number}%`;
    /** 高さ（論理ピクセル、`"full"`、または `"50%"` のようなパーセント）。 */
    h?: number | "full" | `${number}%`;
    /** 最小幅（論理ピクセル）。 */
    minW?: number;
    /** 最大幅（論理ピクセル）。 */
    maxW?: number;
    /** 最小高さ（論理ピクセル）。 */
    minH?: number;
    /** 最大高さ（論理ピクセル）。 */
    maxH?: number;
    /** 余った空間を広げる比率。 */
    grow?: number;
    /** 空間が足りないときに縮める。 */
    shrink?: boolean;
    /** 外側の余白（全辺、左右、上下、上、右、下、左）。 */
    m?: number;
    mx?: number;
    my?: number;
    mt?: number;
    mr?: number;
    mb?: number;
    ml?: number;
    center?: boolean;
    /** 等幅の列数。 */
    cols?: number;
    /** 幅を高さで割った値。 */
    aspect?: number;
    /** true で矩形に、数値で角丸に切り抜く。 */
    clip?: boolean | number;
    corners?: readonly [number, number, number, number];
    outline?: Color;
    outlineWidth?: number;
    /** 放射状グラデーションの半径と中心。 */
    radial?: number;
    cx?: number;
    cy?: number;
    offset?: UiPoint;
    origin?: UiPoint;
    /** 回転角（度）。 */
    rotate?: number;
    scale?: number;
    pressScale?: number;
    pressOffset?: UiPoint;
    hoverGroup?: boolean;
    hoverGroupColor?: Color;
    revealOnHover?: boolean;
    /** ホバーの遷移時間（秒）。 */
    hoverTransition?: number | "instant" | "default";
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed"
      | "move" | "all-scroll" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize"
      | "nwse-resize" | "nesw-resize" | "n-resize" | "e-resize" | "s-resize" | "w-resize"
      | "alias" | "copy" | "crosshair" | "cell" | "zoom-in" | "zoom-out" | "wait";
    shadow?: "sm" | "md" | "lg";
    onMiddlePress?: () => Action | void | Promise<void>;
    /** 出現・消滅時の Rune モーション指定（例 "fade"）。 */
    enter?: string;
    exit?: string;
    layout?: boolean;
    bounce?: boolean | number;
    loop?: UiLoop | `${UiLoop}:essential`;
    raise?: boolean;
    fadeOut?: boolean;
    matched?: string;
    matchedCrop?: boolean;
    dir?: "ltr" | "rtl" | "auto";
    focusable?: boolean;
    helpOpen?: boolean;
    helpSide?: "top" | "left" | "right";
    menuTrigger?: boolean;
    stickBottom?: boolean;
    /** 横スクロール領域。ホイール入力は縦方向のみ。 */
    scrollX?: boolean;
    dragAxis?: "x" | "y";
    onDrag?: (e: { phase: "down" | "move" | "up"; x: number; y: number; fx: number; fy: number; dx: number; dy: number; cancelled: boolean }) => void;
    onScroll?: (e: { x: number; y: number; maxX: number; maxY: number; fy: number }) => void;
    /** 全辺の余白（論理ピクセル）。 */
    pad?: number;
    /** 左右の余白（論理ピクセル）。 */
    px?: number;
    /** 上下の余白（論理ピクセル）。 */
    py?: number;
    /** 上の余白（論理ピクセル）。 */
    pt?: number;
    /** 右の余白（論理ピクセル）。 */
    pr?: number;
    /** 下の余白（論理ピクセル）。 */
    pb?: number;
    /** 左の余白（論理ピクセル）。 */
    pl?: number;
    /** 子要素の間隔（論理ピクセル）。 */
    gap?: number;
    /** 交差軸方向の配置。 */
    align?: "center" | "start" | "end" | "stretch";
    /** 主軸方向の配置。 */
    justify?: "center" | "start" | "end" | "between";
    /** 子要素を折り返すか。 */
    wrap?: boolean;
    /** 背景の塗り色。 */
    fill?: Color;
    /** ホバー時の塗り色。 */
    hover?: Color;
    /** 押下時の塗り色。 */
    press?: Color;
    /** 枠線の色。 */
    border?: Color;
    /**
     * 枠線の幅（論理ピクセル）。
     * @defaultValue 1
     */
    borderWidth?: number;
    /** 角の丸み（論理ピクセル）。 */
    radius?: number;
    /** グラデーションの色（2〜16 色）。 */
    gradient?: readonly [Color, Color, ...Color[]];
    /** グラデーションの角度（度）。 */
    angle?: number;
    /** 不透明度（0〜1）。 */
    opacity?: number;
    /** 中身があふれたら縦にスクロールする。 */
    scrollY?: boolean;
    /**
     * `key` を持つ要素を表示範囲へスクロールする。
     * `false` から `true` に変わったとき、または対象の要素が変わったときだけスクロールする。
     * @defaultValue false
     */
    scrollIntoView?: boolean;
    /** 親に対する固定位置（論理ピクセル）。 */
    pin?: {
      /** 左からの距離（論理ピクセル）。 */
      left?: number;
      /** 上からの距離（論理ピクセル）。 */
      top?: number;
      /** 右からの距離（論理ピクセル）。 */
      right?: number;
      /** 下からの距離（論理ピクセル）。 */
      bottom?: number;
    };
    /** アクセシビリティ上の役割。 */
    role?: string;
    /** 読み上げやツールチップに使うラベル。 */
    label?: string;
    /** 補足説明。 */
    help?: string;
    /** 選択状態か。 */
    selected?: boolean;
    /** 操作を無効にするか。 */
    disabled?: boolean;
    /**
     * 押されたときの処理。
     * Action を返すと実行される。`async` 関数も渡せる。
     * `async` 関数の中でアクションを実行するときは {@link run} を使う。
     */
    onPress?: () => Action | void | Promise<void>;
    /**
     * ホバー状態が変わったときの処理。
     * 処理が終わったときに描き直す。
     * @param e ホバー状態。
     */
    onHover?: (e: { entered: boolean }) => void;
  }

  /**
   * `text` 要素の props。共通 props に文字の指定を加える。
   */
  export interface UiPoint { x?: number; y?: number }
  export type UiLoop = `spin:${number}` | `slide:${number}:${number}:${number}` | `blink:${number}:${number}`;

  export interface RichSegment {
    text: string;
    bold?: boolean;
    italic?: boolean;
    color?: Color;
    weight?: TextProps["weight"];
    mono?: boolean;
    size?: number;
    underline?: boolean | Color;
    strike?: boolean | Color;
    href?: string;
  }
  export type RichChild = string | number | RichSegment | false | null | undefined | readonly RichChild[];

  export interface VirtualListProps extends Omit<BoxProps, "onPress"> {
    count: number;
    estimatedRowHeight: number;
    renderRow: (index: number) => UiNode;
    rowKey?: (index: number) => string | number;
    version?: UiVersion;
    rowVersions?: readonly UiVersion[];
    scrollToIndex?: number;
    onVisibleRows?: (e: { first: number; last: number }) => void;
  }
  export type UiVersion = string | number | boolean | null | readonly UiVersion[];

  /** Rust が生成する描画要素でも標準の配置とクリック・ホバーを使用できる。 */
  export type HostProps = Omit<BoxProps, "onScroll" | "onDrag" | "onMiddlePress">;
  export interface MediaProps extends HostProps {
    /** SVG 本文、画像のデータ URL、または Lottie JSON 本文。 */
    src: string;
    /** 論理ピクセル。SVG ではラスター化する基準サイズも指定する。 */
    size?: number;
  }

  export interface TextProps extends BoxProps {
    tabular?: boolean;
    noWrap?: boolean;
    selectable?: boolean;
    /** 文字サイズ（論理ピクセル）。 */
    size?: number;
    /** 文字の太さ。数値は 100〜900。 */
    weight?: number | "regular" | "medium" | "semibold" | "bold";
    /** 文字色。 */
    color?: Color;
    /** 等幅フォントで描画するか。 */
    mono?: boolean;
    /** 行の高さ（論理ピクセル）。 */
    lineHeight?: number;
    /** 文字間隔（論理ピクセル）。 */
    tracking?: number;
    /** 収まらない文字を省略するか。 */
    truncate?: boolean;
    /** 最大行数。 */
    maxLines?: number;
    /** 文字の揃え方。 */
    textAlign?: "left" | "center" | "right";
  }
}

/**
 * JSX の型定義。
 * 要素は `col`・`row`・`box`・`text`・`spacer` だけ。
 */
declare module "*.svg" { const svg: string; export default svg; }
declare module "*.png" { const url: string; export default url; }
declare module "*.jpg" { const url: string; export default url; }
declare module "*.jpeg" { const url: string; export default url; }
declare module "*.webp" { const url: string; export default url; }

declare namespace JSX {
  /**
   * JSX 要素の型。
   */
  type Element = import("laztty").UiNode;

  /**
   * JSX の属性共通の型。
   */
  interface IntrinsicAttributes {
    /** 要素を識別するキー。 */
    key?: string | number;
  }

  /**
   * `children` 属性に子要素を渡すことを示す。
   */
  interface ElementChildrenAttribute {
    children: {};
  }

  /**
   * 組み込み要素の props。
   */
  interface IntrinsicElements {
    /** 子要素を縦に並べる。 */
    col: import("laztty").BoxProps & {
      /** 子要素。 */
      children?: import("laztty").UiChildren;
    };
    /** 子要素を横に並べる。 */
    row: import("laztty").BoxProps & {
      /** 子要素。 */
      children?: import("laztty").UiChildren;
    };
    /** 枠付きの箱。 */
    box: import("laztty").BoxProps & {
      /** 子要素。 */
      children?: import("laztty").UiChildren;
    };
    /** 文字を描画する。 */
    text: import("laztty").TextProps & {
      /** 子要素。 */
      children?: import("laztty").UiChildren;
    };
    /** 余白を確保する。 */
    spacer: import("laztty").BoxProps;
    rich: import("laztty").TextProps & {
      children?: import("laztty").RichChild;
      onLink?: (e: { href: string }) => void;
    };
    virtualList: import("laztty").VirtualListProps;
    icon: import("laztty").MediaProps & { color?: import("laztty").Color };
    svg: import("laztty").MediaProps & { fit?: "contain" | "cover" };
    image: import("laztty").MediaProps & { fit?: "contain" | "cover" };
    lottie: import("laztty").MediaProps & { paused?: boolean; speed?: number; repeat?: boolean };
    hairline: import("laztty").HostProps & { color?: import("laztty").Color };
    rule: import("laztty").HostProps & { thickness?: number; color?: import("laztty").Color };
    canvas: import("laztty").HostProps & { children?: import("laztty").UiChildren };
    rect: import("laztty").HostProps & { x?: number; y?: number; width?: number; height?: number; r?: number; color?: import("laztty").Color };
    circle: import("laztty").HostProps & { r?: number; color?: import("laztty").Color };
    line: import("laztty").HostProps & { x1?: number; y1?: number; x2?: number; y2?: number; strokeWidth?: number; color?: import("laztty").Color };
    path: import("laztty").HostProps & { d: string; size?: number; color?: import("laztty").Color; strokeWidth?: number };
  }
}

/**
 * 組み込みの配色テーマ。
 * 第三者のテーマの色は iTerm2-Color-Schemes（MIT）から取り、各テーマのライセンスに従う。
 */
declare module "laztty/themes" {
  type Theme = import("laztty").Theme;
  export const lazttyDark: Theme;
  export const lazttyLight: Theme;
  export const catppuccinLatte: Theme;
  export const catppuccinMocha: Theme;
  export const tokyoNightDay: Theme;
  export const tokyoNight: Theme;
  export const gruvboxLight: Theme;
  export const gruvboxDark: Theme;
  export const githubLight: Theme;
  export const githubDark: Theme;
  export const rosePineDawn: Theme;
  export const rosePine: Theme;
}

/**
 * 既定のサイドバーとタブ一覧の UI。
 */
declare module "laztty/defaults" {
  /**
   * 既定のサイドバーを返す。
   * @returns サイドバーの UI ノード。
   */
  export function DefaultSidebar(): import("laztty").UiNode;

  /**
   * タブ一覧を返す。
   * @returns タブ一覧の UI ノード。
   */
  export function TabList(): import("laztty").UiNode;
}

/**
 * コンソール出力。
 */
declare const console: {
  /**
   * ログを出力する。
   * @param data 出力する値。
   */
  log(...data: readonly unknown[]): void;
  /**
   * 警告を出力する。
   * @param data 出力する値。
   */
  warn(...data: readonly unknown[]): void;
  /**
   * エラーを出力する。
   * @param data 出力する値。
   */
  error(...data: readonly unknown[]): void;
};

/**
 * 指定時間後に 1 回だけ処理を実行する。
 * @param handler 実行する処理。
 * @param timeout 待ち時間（ミリ秒）。
 * @returns タイマーの ID。
 */
declare function setTimeout(handler: () => void | Promise<void>, timeout?: number): number;

/**
 * `setTimeout` のタイマーを解除する。
 * @param id タイマーの ID。
 */
declare function clearTimeout(id: number): void;

/**
 * 指定間隔で繰り返し処理を実行する。
 * @param handler 実行する処理。
 * @param timeout 間隔（ミリ秒）。
 * @returns タイマーの ID。
 */
declare function setInterval(handler: () => void | Promise<void>, timeout?: number): number;

/**
 * `setInterval` のタイマーを解除する。
 * @param id タイマーの ID。
 */
declare function clearInterval(id: number): void;
