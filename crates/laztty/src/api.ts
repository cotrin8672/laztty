import type {
  Action,
  Actions,
  ConfigEvent,
  ConfigHandler,
  Keymap,
  Options,
} from 'laztty';

interface Binding {
  key: string;
  mods: string;
  action: Action;
}

const opt: Options = {};
const keys: Binding[] = [];
const keyTables = new Map<string, Binding[]>();
const handlers: Record<ConfigEvent, ConfigHandler[]> = {
  'config-loaded': [],
  'gui-startup': [],
};

function actionFactory<Kind extends string>(kind: Kind) {
  return () => ({ kind });
}

function withValue<Kind extends string, Value>(kind: Kind, value: Value) {
  return { kind, value };
}

const action: Actions = {
  ShowLauncher: actionFactory('ShowLauncher'),
  SpawnTab: actionFactory('SpawnTab'),
  SpawnCommandInNewTab(command) {
    return withValue('SpawnCommandInNewTab', command);
  },
  SpawnWindow: actionFactory('SpawnWindow'),
  SpawnCommandInNewWindow(command) {
    return withValue('SpawnCommandInNewWindow', command);
  },
  Search(source) {
    if (source !== 'CurrentSelectionOrEmptyString') {
      throw new TypeError("Search expects 'CurrentSelectionOrEmptyString'");
    }
    return { kind: 'Search' };
  },
  ClearScrollback(target) {
    if (target !== 'ScrollbackOnly') {
      throw new TypeError("ClearScrollback expects 'ScrollbackOnly'");
    }
    return { kind: 'ClearScrollback' };
  },
  ActivateCommandPalette: actionFactory('ActivateCommandPalette'),
  ActivateCopyMode: actionFactory('ActivateCopyMode'),
  CopyTo(target) {
    if (target !== 'Clipboard') {
      throw new TypeError("CopyTo expects 'Clipboard'");
    }
    return { kind: 'CopyTo' };
  },
  PasteFrom(target) {
    if (target !== 'Clipboard') {
      throw new TypeError("PasteFrom expects 'Clipboard'");
    }
    return { kind: 'PasteFrom' };
  },
  ScrollByPrompt(prompts) {
    return withValue('ScrollByPrompt', prompts);
  },
  ScrollByPage(pages) {
    return withValue('ScrollByPage', pages);
  },
  ScrollByLine(lines) {
    return withValue('ScrollByLine', lines);
  },
  SendString(text) {
    return withValue('SendString', text);
  },
  SplitPane(options) {
    if (Object.keys(options).some((key) => key !== 'direction')) {
      throw new TypeError('SplitPane supports only direction');
    }
    return withValue('SplitPane', options.direction);
  },
  ActivatePaneDirection(direction) {
    return withValue('ActivatePaneDirection', direction);
  },
  AdjustPaneSize(direction, cells) {
    if (!Number.isSafeInteger(cells) || cells < 1) {
      throw new TypeError('AdjustPaneSize expects a positive integer cell count');
    }
    return withValue('AdjustPaneSize', [direction, cells] as const);
  },
  ActivateTabRelative(offset) {
    return withValue('ActivateTabRelative', offset);
  },
  ActivateTab(index) {
    if (typeof index === 'bigint') {
      return withValue('ActivateTab', index.toString());
    }
    if (!Number.isSafeInteger(index)) {
      throw new TypeError('ActivateTab expects a signed safe integer or bigint tab index');
    }
    return withValue('ActivateTab', index);
  },
  CloseCurrentTab({ confirm }) {
    return withValue('CloseCurrentTab', confirm);
  },
  ActivateKeyTable(options) {
    if (typeof options.name !== 'string' || !options.name.trim()) {
      throw new TypeError('ActivateKeyTable expects a nonempty table name');
    }
    return withValue('ActivateKeyTable', options);
  },
  PopKeyTable: actionFactory('PopKeyTable'),
  ReleaseWebViewFocus: actionFactory('ReleaseWebViewFocus'),
  CloseCurrentPane({ confirm }) {
    return withValue('CloseCurrentPane', confirm);
  },
  ReloadConfiguration: actionFactory('ReloadConfiguration'),
  DisableDefaultAssignment: actionFactory('DisableDefaultAssignment'),
  MinimizeWindow: actionFactory('MinimizeWindow'),
  ToggleMaximizeWindow: actionFactory('ToggleMaximizeWindow'),
  CopyOrInterrupt: actionFactory('CopyOrInterrupt'),
  IncreaseFontSize: actionFactory('IncreaseFontSize'),
  DecreaseFontSize: actionFactory('DecreaseFontSize'),
  ResetFontSize: actionFactory('ResetFontSize'),
  ToggleFullScreen: actionFactory('ToggleFullScreen'),
  ToggleBackdrop: actionFactory('ToggleBackdrop'),
};

const modifierNames = new Map([
  ['c', 'CTRL'],
  ['ctrl', 'CTRL'],
  ['control', 'CTRL'],
  ['a', 'ALT'],
  ['alt', 'ALT'],
  ['m', 'ALT'],
  ['meta', 'ALT'],
  ['s', 'SHIFT'],
  ['shift', 'SHIFT'],
]);

const keyAliases = new Map([
  ['cr', 'Enter'],
  ['return', 'Enter'],
  ['bs', 'Backspace'],
  ['del', 'Delete'],
  ['ins', 'Insert'],
]);

function keyChord(lhs: string): Omit<Binding, 'action'> {
  // Separating the modifier prefix leaves the final '-' in <C--> as the key.
  const match = typeof lhs === 'string'
    ? /^(<leader>)?(?:([^<>\s]+)|<((?:[^<>\s-]+-)*)([^<>\s]+)>)$/i.exec(lhs)
    : null;
  if (!match) {
    throw new TypeError('keymap.set expects a key such as F8, <C-S-t>, or <leader>h');
  }
  const [, leader, bareKey, modifierPrefix, bracketKey] = match;
  const modifiers = leader ? ['LEADER'] : [];
  if (modifierPrefix) {
    for (const modifier of modifierPrefix.slice(0, -1).split('-')) {
      const canonical = modifierNames.get(modifier.toLowerCase());
      if (canonical === undefined) {
        throw new TypeError(`Unsupported key modifier '${modifier}' in '${lhs}'`);
      }
      modifiers.push(canonical);
    }
  }
  const key = bareKey ?? bracketKey;
  return { key: keyAliases.get(key.toLowerCase()) ?? key, mods: modifiers.join('|') };
}

const keymap: Keymap = {
  set(lhs, bindingAction, options) {
    if (bindingAction === null || typeof bindingAction !== 'object' || typeof bindingAction.kind !== 'string') {
      throw new TypeError('keymap.set expects an action such as action.SpawnTab()');
    }
    if (options !== undefined && (
      options === null || typeof options !== 'object' ||
      Object.keys(options).some((key) => key !== 'table')
    )) {
      throw new TypeError('keymap.set supports only the table option');
    }
    const binding = { ...keyChord(lhs), action: bindingAction };
    const table = options?.table;
    if (table === undefined) {
      keys.push(binding);
      return;
    }
    if (typeof table !== 'string' || !table.trim()) {
      throw new TypeError('keymap.set expects a nonempty table name');
    }
    const bindings = keyTables.get(table) ?? [];
    bindings.push(binding);
    keyTables.set(table, bindings);
  },
};

function on(event: ConfigEvent, handler: ConfigHandler): void {
  if (event !== 'config-loaded' && event !== 'gui-startup') {
    throw new TypeError(`Unsupported configuration event '${event}'`);
  }
  if (typeof handler !== 'function') {
    throw new TypeError('A configuration event handler must be a function');
  }
  handlers[event].push(handler);
}

function font(family: string): string {
  if (typeof family !== 'string' || !family.trim()) {
    throw new TypeError('font expects a family name');
  }
  return family;
}

const { __lazttyConfigDir: configDir } = globalThis as typeof globalThis & {
  __lazttyConfigDir: string;
};

export const laztty = Object.freeze({
  opt,
  action: Object.freeze(action),
  keymap: Object.freeze(keymap),
  on,
  configDir,
  font,
});

function runHandlers(event: ConfigEvent): void {
  for (const handler of handlers[event]) {
    const result: unknown = handler(opt);
    if (result instanceof Promise) {
      throw new TypeError(`'${event}' handlers must be synchronous`);
    }
  }
}

export function finishConfig(startup: boolean): string {
  runHandlers('config-loaded');
  if (startup) {
    runHandlers('gui-startup');
  }
  if ('keys' in opt || 'key_tables' in opt) {
    throw new TypeError('Use keymap.set to assign keys and key tables');
  }
  const config = { ...opt, keys, key_tables: Object.fromEntries(keyTables) };
  return JSON.stringify(config, (key, value: unknown) => {
    if (typeof value === 'number' && !Number.isFinite(value)) {
      throw new TypeError(`'${key}' expects a finite number`);
    }
    if (typeof value === 'function' || typeof value === 'symbol' || typeof value === 'bigint') {
      throw new TypeError(`'${key}' cannot contain a ${typeof value} value`);
    }
    return value;
  });
}
