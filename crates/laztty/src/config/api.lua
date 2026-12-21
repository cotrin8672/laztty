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
end

for _, kind in ipairs({
  'ShowLauncher', 'SpawnTab', 'SpawnWindow', 'ActivateCommandPalette', 'ActivateCopyMode',
  'PopKeyTable', 'ReleaseWebViewFocus', 'ReloadConfiguration',
  'MinimizeWindow', 'ToggleMaximizeWindow', 'CopyOrInterrupt', 'IncreaseFontSize',
  'DecreaseFontSize', 'ResetFontSize', 'ToggleFullScreen', 'ToggleBackdrop',
}) do
  local function factory() return {kind = kind} end
  register(kind, factory)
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

-- Keep key notation independent of VK numbers and the current keyboard layout.
-- A single parser is used by set, del, equality, leader expansion and string RHS.
local masks = {s=1, a=2, m=2, c=4, d=8}
local names = {cr='cr', esc='esc', bs='bs', del='del', tab='tab', space=' ', up='up',
  down='down', left='left', right='right', home='home', ['end']='end', pageup='pageup',
  pagedown='pagedown', insert='insert', lt='<', bslash='\\', bar='|'}
for i=1,24 do names['f' .. i]='f' .. i end
local function sequence(text, leader)
  assert(type(text)=='string' and text~='', 'expected a non-empty key sequence')
  local result, i = {}, 1
  while i <= #text do
    local mask, key = 0, nil
    if text:sub(i,i) ~= '<' then
      local last = utf8.offset(text,2,i) or #text+1
      key, i = text:sub(i,last-1), last
      if key:match('^%u$') then key, mask = key:lower(), 1 end
    else
      local last = assert(text:find('>',i+1,true), 'unterminated key notation')
      local word = text:sub(i+1,last-1):lower()
      i = last+1
      if word == 'leader' then
        assert(leader, '<leader> cannot occur here')
        result[#result+1] = leader
      else
        while #word > 1 and word:sub(2,2)=='-' do
          local flag = assert(masks[word:sub(1,1)], 'invalid key modifier: '..word)
          assert(mask & flag == 0, 'duplicate key modifier: '..word)
          mask, word = mask | flag, word:sub(3)
        end
        key = names[word] or (#word==1 and word)
        assert(key, 'unknown key: '..word)
      end
    end
    if key then result[#result+1] = {key,mask} end
  end
  return result
end

local escapes = {cr='\r', esc='\27', bs='\127', del='\27[3~', tab='\t', up='\27[A',
  down='\27[B', right='\27[C', left='\27[D', home='\27[H', ['end']='\27[F',
  pageup='\27[5~', pagedown='\27[6~', insert='\27[2~'}
local fkeys = {11,12,13,14,15,17,18,19,20,21,23,24,25,26,28,29,31,32,33,34,42,43,44,45}
local function bytes(chord)
  local key,m = chord[1],chord[2]
  local flag = 1 + (m & 1) + (m & 2) + (m & 4) + (m & 8)
  if key=='tab' and m==1 then return '\27[Z' end
  local f = tonumber(key:match('^f(%d+)$'))
  if f and f<=4 then
    local tail = string.char(79+f)
    return m==0 and '\27O'..tail or ('\27[1;%d%s'):format(flag,tail)
  end
  local s = f and ('\27[%d~'):format(fkeys[f]) or escapes[key]
  if s and s:sub(1,2)=='\27[' then
    if m==0 then return s end
    local param,final=s:match('^.%[(%d*)(.)$')
    return ('\27[%s;%d%s'):format(param=='' and 1 or param,flag,final)
  end
  assert(m & 1 == 0 or not key:match('^[%d%p]$'),
    'ambiguous shifted symbol in key string: use the resulting character literally')
  s = s or key
  if m & 8 ~= 0 then return ('\27[%d;%du'):format(utf8.codepoint(s),flag) end
  if m & 1 ~= 0 then s=s:upper() end
  if m & 4 ~= 0 then
    local k=s:upper():byte()
    if #s~=1 or not (k==32 or k>=64 and k<=95 or k==63) then return ('\27[%d;%du'):format(utf8.codepoint(s),flag) end
    s=string.char(k==63 and 127 or k & 31)
  end
  return m & 2 ~= 0 and '\27'..s or s
end

module.g, module.o = {mapleader='\\'}, {timeoutlen=...}
module.keymap = {}
local mappings = {}
local function change(mode, lhs, rhs, opts)
  if opts==nil then opts={} end
  assert(type(opts)=='table','keymap options must be a table')
  for k,v in pairs(opts) do
    assert(k=='desc' and type(v)=='string' or k=='unique' and type(v)=='boolean', 'invalid keymap option: '..tostring(k))
  end
  local leader = sequence(module.g.mapleader)
  assert(#leader==1,'mapleader must be one key')
  local keys=sequence(lhs,leader[1])
  local parts={}
  for n,chord in ipairs(keys) do parts[n]=('%d:%d:%s'):format(chord[2],#chord[1],chord[1]) end
  local id=table.concat(parts)
  if type(rhs)=='string' then
    local output={}
    if rhs~='' then for n,chord in ipairs(sequence(rhs)) do output[n]=bytes(chord) end end
    rhs=act.send_string(table.concat(output))
  end
  if type(mode)=='string' then mode={mode} end
  assert(type(mode)=='table' and #mode>0,'expected a mode or list of modes')
  local modes={}
  for k,name in pairs(mode) do
    assert(math.type(k)=='integer' and k>=1 and k<=#mode and type(name)=='string','invalid mode list')
    assert(not name:match('^[ivxsotc]$') and (name=='' or name:match('%S')), 'unsupported mode: '..name)
    local target=name=='' and 'n' or name
    local tablemap=mappings[target] or {}
    assert(rhs or tablemap[id], 'no such key mapping: '..lhs)
    assert(not(rhs and opts.unique and tablemap[id]), 'duplicate key mapping: '..lhs)
    modes[k]=target
  end
  for i=1,#mode do assert(modes[i],'mode list must not contain gaps') end
  for _,name in ipairs(modes) do
    mappings[name]=mappings[name] or {}
    mappings[name][id]=rhs and {keys=keys,lhs=lhs,action=rhs,desc=opts.desc} or nil
  end
end
function module.keymap.set(mode,lhs,rhs,opts)
  local t=type(rhs)
  assert(t=='string' or t=='function' or t=='table','expected an action, key function or key string')
  change(mode,lhs,rhs,opts)
end
function module.keymap.del(mode,lhs,opts) change(mode,lhs,nil,opts) end
function module.finish(config)
  local resume = config.program_resume
  if type(resume) == 'string' then
    assert(resume == 'off' or resume == 'ask', "program_resume expects 'off' or 'ask'")
    config.program_resume = {mode = resume}
  end
  assert(math.type(module.o.timeoutlen)=='integer' and module.o.timeoutlen>=0 and module.o.timeoutlen<=4294967295,'invalid timeoutlen')
  return mappings,module.o.timeoutlen
end
return module
