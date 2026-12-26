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
   * イベントハンドラを登録する。
   * 設定ファイルの評価中にだけ呼べる。複数登録でき、戻り値を呼ぶとその登録だけを解除する。
   * ハンドラはアクションを返すとそれを実行し、`undefined` を返すと何もしない。`null` はエラーになる。
   * ハンドラは Promise を返せない。実行時間の上限は 1 回 100 ms。
   * @param name イベント名。
   * @param handler イベント受信時に呼ばれるハンドラ。
   * @returns 登録を解除する関数。
   */
  export function on<K extends keyof Events>(
    name: K,
    handler: (event: Events[K]) => Action | void,
  ): () => void;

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

  /** 端末・カーソル・選択・分割線の配色。 */
  export interface Colors {
    /**
     * 既定の文字色。
     * @defaultValue `#ffffff`
     * 範囲: `#RRGGBB`（7 文字、16 進数 6 桁）
     * 反映: セッションで共有
     */
    foreground?: Color;
    /**
     * 既定の背景色。
     * @defaultValue `#16181a`
     * 範囲: `#RRGGBB`（7 文字、16 進数 6 桁）
     * 反映: セッションで共有
     */
    background?: Color;
    /**
     * ペイン分割線の色。
     * @defaultValue `#7b8496`
     * 範囲: `#RRGGBB`（7 文字、16 進数 6 桁）
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    split?: Color;
    /**
     * Acrylic のアクティブペインの光彩色。
     * @defaultValue `#8edbb4`
     * 範囲: `#RRGGBB`（7 文字、16 進数 6 桁）
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    paneFocusGlow?: Color;
    /**
     * ANSI 通常色 8 色。
     * @defaultValue 8 色定義
     * 範囲: `#RRGGBB` を 8 要素持つ readonly タプル
     * 反映: セッションで共有
     */
    ansi?: readonly [Color, Color, Color, Color, Color, Color, Color, Color];
    /**
     * ANSI 高輝度色 8 色。
     * @defaultValue 8 色定義
     * 範囲: `#RRGGBB` を 8 要素持つ readonly タプル
     * 反映: セッションで共有
     */
    brights?: readonly [Color, Color, Color, Color, Color, Color, Color, Color];
    /**
     * ブロックカーソルに重なる文字の色。
     * @defaultValue `#16181a`
     * 範囲: `#RRGGBB`（7 文字、16 進数 6 桁）
     * 反映: セッションで共有
     */
    cursorFg?: Color;
    /**
     * カーソル本体の色。
     * @defaultValue `#ffffff`
     * 範囲: `#RRGGBB`（7 文字、16 進数 6 桁）
     * 反映: セッションで共有
     */
    cursorBg?: Color;
    /**
     * カーソル輪郭の色。
     * @defaultValue `#ffffff`
     * 範囲: `#RRGGBB`（7 文字、16 進数 6 桁）
     * 反映: セッションで共有
     */
    cursorBorder?: Color;
    /**
     * 選択範囲・検索強調の文字色。
     * @defaultValue `#ffffff`
     * 範囲: `#RRGGBB`（7 文字、16 進数 6 桁）
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    selectionFg?: Color;
    /**
     * 選択範囲・検索強調の背景色。
     * @defaultValue `#3c4048`
     * 範囲: `#RRGGBB`（7 文字、16 進数 6 桁）
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    selectionBg?: Color;
    /**
     * Leader 待機中と IME 変換中のカーソル色。
     * @defaultValue `#ffbd5e`
     * 範囲: `#RRGGBB`（7 文字、16 進数 6 桁）
     * 反映: 各ウィンドウの起動・再読み込み時
     */
    composeCursor?: Color;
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

  /** 再開規則の引数 1 個分。固定文字列または UUID。 */
  export type ResumeRuleArg = string | { type: "uuid" };

  /** 再開を自動許可するための 1 規則。 */
  export interface ResumeRule {
    /**
     * 実行ファイルの絶対パス。
     * 範囲: 絶対パス
     * 反映: 通常権限のローカルセッションの作成時・復旧時
     */
    executable: string;
    /**
     * 作業フォルダーの基点の絶対パス。
     * 範囲: 絶対パス
     * 反映: 通常権限のローカルセッションの作成時・復旧時
     */
    cwdUnder: string;
    /**
     * 実行ファイルを除いた引数の並び。固定文字列と `{ type: "uuid" }` の並び。最大 63 個。
     * 範囲: readonly ResumeRuleArg[]
     * 反映: 通常権限のローカルセッションの作成時・復旧時
     */
    args: readonly ResumeRuleArg[];
  }

  /**
   * テーブル形式のアプリ再開設定。
   * `"allowlist"` のときは `rules` が必須。
   * 規則は最大 64 件、各規則の args は最大 63 個。
   * 反映: 通常権限のローカルセッションの作成時・復旧時
   */
  export type ResumeRules =
    | { mode: "off" | "ask" }
    | { mode: "allowlist"; rules: readonly ResumeRule[] };

  /** 設定のルート。 */
  export interface Config {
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
       * 関数は 1 回 100 ms 以内に戻り値を返し、Promise を返せない。
       * @defaultValue `"off"`
       * 範囲: `"off"` | `"ask"` | ResumeRules | ((candidate: ResumeCandidate) => "ask" | "skip")
       * 反映: 通常権限のローカルセッションの作成時・復旧時
       */
      resume?:
        | "off"
        | "ask"
        | ResumeRules
        | ((candidate: ResumeCandidate) => "ask" | "skip");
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
     * 端末・カーソル・選択・分割線の配色。
     * @defaultValue ダーク配色
     * 反映: 項目により異なる（各項目を参照）
     */
    colors?: Colors;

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
   * `undefined` を返すとキーを消費する。`null` はエラーになる。Promise は返せない。実行時間の上限は 1 回 100 ms。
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

  /** イベント時点のペイン情報。 */
  export interface Pane {
    /** ペインの ID。 */
    readonly id: number;
    /** その時点でペインのプログラムが設定しているユーザー変数（OSC 1337;SetUserVar の値）。 */
    readonly userVars: Readonly<Record<string, string>>;
  }

  /**
   * イベント名とイベント内容の対応。
   * どちらのイベントも、フォーカス中のウィンドウで選択中のペインだけが対象。
   */
  export interface Events {
    /** コマンドの終了通知。 */
    readonly commandFinished: { pane: Pane; exitCode: number };
    /** ユーザー変数の変更通知。 */
    readonly userVarChanged: { pane: Pane; name: string; value: string };
  }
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
