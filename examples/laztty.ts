/// <reference path="./laztty.d.ts" />

import { laztty } from 'laztty';

const { opt, action, keymap } = laztty;

opt.default_prog = ['nu'];
opt.color_output = 'always';
opt.font = laztty.font('UDEV Gothic 35NFLG');
opt.font_size = 11;
opt.synthetic_bold = true;
opt.window_decorations = 'RESIZE';
opt.win32_system_backdrop = 'Acrylic';
opt.window_background_opacity = 0;
opt.start_maximized = true;
opt.show_status_line = true;
opt.initial_cols = 80;
opt.initial_rows = 25;
opt.default_cursor_style = 'BlinkingBlock';
opt.cursor_blink_rate = 500;
opt.report_unmodified_auxiliary_buttons = false;

opt.colors = {
  foreground: '#ffffff',
  background: '#16181a',
  split: '#7b8496',
  cursor_fg: '#16181a',
  cursor_bg: '#ffffff',
  cursor_border: '#ffffff',
  compose_cursor: '#ffbd5e',
  selection_fg: '#ffffff',
  selection_bg: '#3c4048',
  ansi: ['#16181a', '#ff6e5e', '#5eff6c', '#f1ff5e', '#5ea1ff', '#bd5eff', '#5ef1ff', '#ffffff'],
  brights: ['#3c4048', '#ff6e5e', '#5eff6c', '#f1ff5e', '#5ea1ff', '#bd5eff', '#5ef1ff', '#ffffff'],
};

opt.leader = { key: 'q', mods: 'CTRL', timeout_milliseconds: 1000 };
keymap.set('<C-S-t>', action.SpawnTab());
keymap.set('<leader>s', action.ActivateKeyTable({ name: 'resize_mode', one_shot: false }));
keymap.set('<leader>x', action.CloseCurrentPane({ confirm: true }));

const resizeMode = { table: 'resize_mode' };
const directions = { h: 'Left', j: 'Down', k: 'Up', l: 'Right' } as const;
for (const [key, direction] of Object.entries(directions)) {
  keymap.set(`<leader>${key}`, action.SplitPane({ direction }));
  keymap.set(`<A-${key}>`, action.ActivatePaneDirection(direction));
  keymap.set(key, action.AdjustPaneSize(direction, 1), resizeMode);
}
keymap.set('<Esc>', action.PopKeyTable(), resizeMode);
keymap.set('<CR>', action.PopKeyTable(), resizeMode);

keymap.set('<C-S-p>', action.ActivateCommandPalette());
keymap.set('<C-S-r>', action.ReloadConfiguration());
keymap.set('<C-c>', action.CopyOrInterrupt());
keymap.set('<C-v>', action.PasteFrom('Clipboard'));
keymap.set('<S-CR>', action.SendString('\n'));
keymap.set('<C-+>', action.IncreaseFontSize());
keymap.set('<C-=>', action.IncreaseFontSize());
keymap.set('<C-->', action.DecreaseFontSize());
keymap.set('<C-0>', action.ResetFontSize());
keymap.set('<C-S-n>', action.ToggleFullScreen());
keymap.set('<C-S-b>', action.ToggleBackdrop());
