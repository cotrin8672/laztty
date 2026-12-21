local module = { action = {} }

function module.config_builder()
  return {}
end

function module.font(family)
  assert(type(family) == 'string' and family:match('%S'), 'font expects a family name')
  return family
end


local act = module.action
local function register(kind, factory)
  local alias = kind:gsub('WebView', 'Webview'):gsub('%u', function(c) return '_' .. c:lower() end):sub(2)
  act[alias] = factory
  act[kind] = factory
end

for _, kind in ipairs({
  'ShowLauncher', 'SpawnTab', 'SpawnWindow', 'ActivateCommandPalette', 'ActivateCopyMode',
  'PopKeyTable', 'ReleaseWebViewFocus', 'ReloadConfiguration', 'DisableDefaultAssignment',
  'MinimizeWindow', 'ToggleMaximizeWindow', 'CopyOrInterrupt', 'IncreaseFontSize',
  'DecreaseFontSize', 'ResetFontSize', 'ToggleFullScreen', 'ToggleBackdrop',
}) do
  local function factory() return {kind = kind} end
  register(kind, factory)
  -- PascalCase unit actions can be bound directly or called as factories.
  act[kind] = setmetatable(factory(), {__call = factory})
end

for _, kind in ipairs({
  'SpawnCommandInNewTab', 'SpawnCommandInNewWindow', 'SpawnSshInNewTab', 'SpawnSshInNewWindow',
  'ScrollByPrompt', 'ScrollByPage',
  'ScrollByLine', 'SendString', 'ActivateTabRelative', 'ActivateTab', 'ActivateKeyTable',
}) do
  register(kind, function(value) return {kind = kind, value = value} end)
end

register('SetCursorColor', function(color)
  return {kind = 'SetCursorColor', value = {color = color}}
end)

for kind, target in pairs({Search = 'CurrentSelectionOrEmptyString', ClearScrollback = 'ScrollbackOnly',
    CopyTo = 'Clipboard', PasteFrom = 'Clipboard'}) do
  register(kind, function(value)
    assert(value == target, kind .. ' expects ' .. target)
    return {kind = kind}
  end)
end

local function direction(value)
  local names = {left = 'Left', right = 'Right', up = 'Up', down = 'Down'}
  return assert(names[value:lower()], 'invalid pane direction')
end
register('SplitPane', function(options)
  for k in pairs(options) do assert(k == 'direction', 'split_pane expects direction') end
  return {kind = 'SplitPane', value = direction(options.direction)}
end)
register('ActivatePaneDirection', function(value)
  return {kind = 'ActivatePaneDirection', value = direction(value)}
end)
register('AdjustPaneSize', function(value, cells)
  if type(value) == 'table' then
    assert(cells == nil, 'adjust_pane_size expects direction and cell count')
    for key in pairs(value) do
      assert(key == 1 or key == 2, 'adjust_pane_size expects direction and cell count')
    end
    value, cells = value[1], value[2]
  end
  assert(math.type(cells) == 'integer' and cells > 0, 'expected positive cell count')
  return {kind = 'AdjustPaneSize', value = {direction(value), cells}}
end)
register('AdjustSidebarWidth', function(columns)
  assert(math.type(columns) == 'integer' and columns ~= 0 and columns >= -32768 and columns <= 32767,
    'adjust_sidebar_width expects a non-zero column count between -32768 and 32767')
  return {kind = 'AdjustSidebarWidth', value = columns}
end)
for _, kind in ipairs({'CloseCurrentPane', 'CloseCurrentTab'}) do
  register(kind, function(options) return {kind = kind, value = options.confirm} end)
end

local modifiers = {c='CTRL', ctrl='CTRL', control='CTRL', a='ALT', alt='ALT', m='ALT',
  s='SHIFT', shift='SHIFT', super='SUPER', win='SUPER', windows='SUPER', hyper='HYPER', meta='META'}
local key_names = {cr='Enter', ['return']='Enter', bs='Backspace', del='Delete', ins='Insert'}
local assignments = {}
module.keymap = {}
function module.keymap.set(lhs, action, options)
  local mods = {}
  if lhs:sub(1,8):lower() == '<leader>' then
    mods[1] = 'LEADER'
    lhs = lhs:sub(9)
  end
  local key = lhs:match('^<([^<>%s]+)>$')
  if key then
    while true do
      local modifier, rest = key:match('^([^-]+)%-(.+)$')
      if not modifier then break end
      mods[#mods+1] = assert(modifiers[modifier:lower()], 'invalid modifier ' .. modifier)
      key = rest
    end
  else
    key = assert(lhs:match('^[^<>%s]+$'), 'invalid key chord')
  end
  if options then
    for k,v in pairs(options) do
      assert(k == 'table' and type(v) == 'string' and v:match('%S'), 'expected a named key table')
    end
  end
  local name = options and options.table or false
  assignments[name] = assignments[name] or {}
  table.insert(assignments[name], {key = key_names[key:lower()] or key, mods = table.concat(mods, '|'), action = action})
end

function module.finish(config)
  local resume = config.program_resume
  if type(resume) == 'string' then
    assert(resume == 'off' or resume == 'ask', "program_resume expects 'off' or 'ask'")
    config.program_resume = {mode = resume}
  end
  for name, bindings in pairs(assignments) do
    local target
    if name then
      config.key_tables = config.key_tables or {}
      config.key_tables[name] = config.key_tables[name] or {}
      target = config.key_tables[name]
    else
      config.keys = config.keys or {}
      target = config.keys
    end
    for _, binding in ipairs(bindings) do table.insert(target, binding) end
  end
end

return module
