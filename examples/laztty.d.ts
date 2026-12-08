declare module 'laztty' {
  export type Direction = 'Left' | 'Right' | 'Up' | 'Down';
  export type DirectionInput = Direction | Lowercase<Direction>;
  export type CursorStyle =
    | 'BlinkingBlock'
    | 'SteadyBlock'
    | 'BlinkingBar'
    | 'SteadyBar'
    | 'BlinkingUnderline'
    | 'SteadyUnderline';

  export interface LaunchCommand {
    args: readonly string[];
    label?: string;
    cwd?: string;
  }

  type AnsiColors = readonly [string, string, string, string, string, string, string, string];

  export interface Colors {
    foreground?: string;
    background?: string;
    split?: string;
    ansi?: AnsiColors;
    brights?: AnsiColors;
    cursor_fg?: string;
    cursor_bg?: string;
    cursor_border?: string;
    selection_fg?: string;
    selection_bg?: string;
    compose_cursor?: string;
  }

  export interface Leader {
    key: string;
    mods?: string;
    timeout_milliseconds?: number;
  }

  export interface StatusLine {
    background?: string;
    surface?: string;
    accent?: string;
    tab_max_width?: number;
    directory_max_width?: number;
  }

  export interface GridWebViewConfig {
    html: string;
    column?: number;
    row?: number;
    columns: number;
    rows: number;
  }

  export interface Options {
    default_prog?: string[];
    launch_menu?: LaunchCommand[];
    color_output?: 'auto' | 'always' | 'never';
    font?: string;
    font_size?: number;
    font_zoom_factor?: number;
    synthetic_bold?: boolean;
    window_decorations?: 'RESIZE' | 'TITLE | RESIZE' | 'TITLE|RESIZE' | 'FULL';
    window_background_opacity?: number;
    backdrop_toggle_opacity?: number;
    win32_system_backdrop?: 'Acrylic' | 'Disable';
    colors?: Colors;
    leader?: Leader;
    report_unmodified_auxiliary_buttons?: boolean;
    start_maximized?: boolean;
    show_status_line?: boolean;
    status_line?: StatusLine;
    webview?: GridWebViewConfig;
    initial_cols?: number;
    initial_rows?: number;
    default_cursor_style?: CursorStyle;
    cursor_blink_rate?: number;
  }

  type UnitAction<Kind extends string> = { readonly kind: Kind };
  type ValueAction<Kind extends string, Value> = UnitAction<Kind> & { readonly value: Value };
  type SimpleActionKind =
    | 'ShowLauncher'
    | 'SpawnTab'
    | 'SpawnWindow'
    | 'ActivateCommandPalette'
    | 'ActivateCopyMode'
    | 'PopKeyTable'
    | 'ReleaseWebViewFocus'
    | 'ReloadConfiguration'
    | 'DisableDefaultAssignment'
    | 'MinimizeWindow'
    | 'ToggleMaximizeWindow'
    | 'CopyOrInterrupt'
    | 'IncreaseFontSize'
    | 'DecreaseFontSize'
    | 'ResetFontSize'
    | 'ToggleFullScreen'
    | 'ToggleBackdrop';

  export interface KeyTableActivation {
    name: string;
    one_shot?: boolean;
  }

  interface ActionFactories {
    SpawnCommandInNewTab(command: LaunchCommand): ValueAction<'SpawnCommandInNewTab', LaunchCommand>;
    SpawnCommandInNewWindow(command: LaunchCommand): ValueAction<'SpawnCommandInNewWindow', LaunchCommand>;
    Search(source: 'CurrentSelectionOrEmptyString'): UnitAction<'Search'>;
    ClearScrollback(target: 'ScrollbackOnly'): UnitAction<'ClearScrollback'>;
    CopyTo(target: 'Clipboard'): UnitAction<'CopyTo'>;
    PasteFrom(target: 'Clipboard'): UnitAction<'PasteFrom'>;
    ScrollByPrompt(prompts: number): ValueAction<'ScrollByPrompt', number>;
    ScrollByPage(pages: number): ValueAction<'ScrollByPage', number>;
    ScrollByLine(lines: number): ValueAction<'ScrollByLine', number>;
    SendString(text: string): ValueAction<'SendString', string>;
    SplitPane(options: { direction: DirectionInput }): ValueAction<'SplitPane', Direction>;
    ActivatePaneDirection(direction: DirectionInput): ValueAction<'ActivatePaneDirection', Direction>;
    AdjustPaneSize(direction: DirectionInput, cells: number): ValueAction<'AdjustPaneSize', readonly [Direction, number]>;
    ActivateTabRelative(offset: number): ValueAction<'ActivateTabRelative', number>;
    ActivateTab(index: number | bigint): ValueAction<'ActivateTab', number | string>;
    CloseCurrentTab(options: { confirm: boolean }): ValueAction<'CloseCurrentTab', boolean>;
    ActivateKeyTable(options: KeyTableActivation): ValueAction<'ActivateKeyTable', KeyTableActivation>;
    CloseCurrentPane(options: { confirm: boolean }): ValueAction<'CloseCurrentPane', boolean>;
  }

  export type PascalCaseActions = ActionFactories & {
    readonly [Kind in SimpleActionKind]: () => UnitAction<Kind>;
  };

  type SnakeCase<Name extends string> = Name extends `${infer First}${infer Rest}`
    ? `${First extends Lowercase<First> ? First : `_${Lowercase<First>}`}${SnakeCase<Rest>}`
    : Name;

  type WebViewWord<Name extends string> = Name extends `${infer Prefix}WebView${infer Rest}`
    ? `${Prefix}Webview${WebViewWord<Rest>}`
    : Name;

  export type Actions = PascalCaseActions & {
    readonly [Name in keyof PascalCaseActions as SnakeCase<Uncapitalize<WebViewWord<Name>>>]: PascalCaseActions[Name];
  };

  export type Action = ReturnType<Actions[keyof Actions]>;

  export interface KeymapOptions {
    table?: string;
  }

  export interface Keymap {
    set(lhs: string, action: Action, options?: KeymapOptions): void;
  }

  export type ConfigEvent = 'config-loaded' | 'gui-startup';
  export type UserVarHandler = (paneId: string, name: string, value: string, vars: Readonly<Record<string, string | undefined>>) => void;
  export type ConfigHandler = (options: Options) => void;

  export const laztty: {
    readonly opt: Options;
    readonly action: Readonly<Actions>;
    readonly keymap: Readonly<Keymap>;
    readonly configDir: string;
    formatPaneTitle(handler: (vars: Readonly<Record<string, string | undefined>>, title: string) => string): void;
    on(event: 'user-var-changed', handler: UserVarHandler): void;
    on(event: ConfigEvent, handler: ConfigHandler): void;
    font(family: string): string;
  };
}
