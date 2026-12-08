local M = {
  name = 'laztty',
  protocol_version = '3.0.0',
}

local directions = { left = 'Left', right = 'Right', up = 'Up', down = 'Down' }
local replies = {
  focus = { result = 'focused', field = 'moved' },
  resize = { result = 'resized', field = 'resized' },
}
local response_timeout_ms = 100
local reconnect_interval_ms = 250

local target
local bridge
local next_start_ms = 0

local function get_target()
  local exe = vim.env.LAZTTY_EXE
  local session = vim.env.LAZTTY_SESSION
  local generation = vim.env.LAZTTY_SESSION_ID
  local pane_id = vim.env.LAZTTY_PANE_ID
  if not (exe and session and generation and pane_id) or session == '' or generation == '' then
    return nil
  end
  if not pane_id:match('^[0-9]+$') or (#pane_id > 1 and pane_id:sub(1, 1) == '0')
    or #pane_id > 20 or (#pane_id == 20 and pane_id > '18446744073709551615') then
    return nil
  end
  if vim.fn.executable(exe) ~= 1 then
    return nil
  end
  return {
    command = { exe, 'session', 'control', session, '--stdio', '--session-id', generation },
    pane_id = pane_id,
  }
end

local function stop_bridge(current)
  if bridge == current then
    bridge = nil
    pcall(vim.fn.chanclose, current.id)
    -- EOF normally stops the helper. Keep Windows process termination off the key path.
    vim.defer_fn(function()
      if current.id then
        pcall(vim.fn.jobstop, current.id)
      end
    end, reconnect_interval_ms)
  end
end

local function on_stdout(id, data)
  local current = bridge
  if not current or current.id ~= id then
    return
  end
  local pending = current.pending
  if not pending or pending.line ~= nil or (#data == 1 and data[1] == '') then
    stop_bridge(current)
    return
  end
  if #data > 2 or (#data == 2 and data[2] ~= '') then
    stop_bridge(current)
    return
  end
  -- Neovim splits each chunk at newlines. The first item may continue an earlier chunk.
  pending.partial = pending.partial .. data[1]
  if #data == 2 then
    pending.line = pending.partial
  end
end

local function start_bridge()
  local now_ms = vim.uv.hrtime() / 1e6
  if now_ms < next_start_ms then
    return nil
  end
  next_start_ms = now_ms + reconnect_interval_ms
  local current = {}
  local ok, id = pcall(vim.fn.jobstart, target.command, {
    on_stdout = on_stdout,
    on_exit = function()
      current.id = nil
      if bridge == current then
        bridge = nil
      end
    end,
  })
  if ok and id > 0 then
    current.id = id
    bridge = current
  end
  return bridge
end

-- Return nil when a sent request has no confirmed outcome.
local function request(operation, direction, cells)
  local side = directions[direction]
  if not target or not side then
    return false
  end
  local current = bridge or start_bridge()
  if not current or current.pending then
    return false
  end

  -- A pane ID may exceed the integer precision of a Lua number.
  local line = ('{"op":"%s","pane_id":%s,"direction":"%s"'):format(operation, target.pane_id, side)
  if cells then
    line = line .. (',"cells":%d'):format(cells)
  end
  local pending = { partial = '' }
  current.pending = pending
  local sent, bytes = pcall(vim.fn.chansend, current.id, line .. '}\n')
  if not sent or bytes == 0 then
    stop_bridge(current)
    return false
  end

  local ok, completed = pcall(vim.wait, response_timeout_ms, function()
    return pending.line ~= nil or bridge ~= current
  end, 5)
  current.pending = nil
  if ok and completed and pending.line then
    local decoded, reply = pcall(vim.json.decode, pending.line)
    if decoded and type(reply) == 'table' then
      if type(reply.error) == 'string' then
        return false
      end
      local expected = replies[operation]
      if reply.result == expected.result and type(reply[expected.field]) == 'boolean' then
        return reply[expected.field]
      end
    end
  end

  -- Discard this stream so a delayed reply cannot satisfy the next request.
  stop_bridge(current)
  return nil
end

function M.detect()
  return get_target() ~= nil
end

function M.activate()
  if target then
    return
  end
  target = get_target()
  if target then
    start_bridge()
  end
end

function M.move(direction)
  -- A sent request may already have moved focus. Consume that key on a lost reply.
  return request('focus', direction) ~= false
end

function M.resize(direction, opts)
  local cells = (opts or {}).amount
  if cells == nil then
    cells = 1
  end
  if type(cells) ~= 'number' or cells < 1 or cells > 2147483647 or cells % 1 ~= 0 then
    return false
  end
  return request('resize', direction, cells) == true
end

return M
