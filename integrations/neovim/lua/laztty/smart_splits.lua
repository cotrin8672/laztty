local M = {
  name = 'laztty',
  protocol_version = '3.0.0',
}

local directions = { left = 'Left', right = 'Right', up = 'Up', down = 'Down' }
local replies = {
  focus = { result = 'focused', field = 'moved' },
  resize = { result = 'resized', field = 'resized' },
}
local first_response_timeout_ms = 1000
local response_timeout_ms = 100
local reconnect_interval_ms = 250
local stderr_limit = 4096

local target
local bridge
local last_attempt
local next_start_ms = 0

local function get_target()
  local exe = vim.env.LAZTTY_EXE
  local session = vim.env.LAZTTY_SESSION
  local generation = vim.env.LAZTTY_SESSION_ID
  local pane_id = vim.env.LAZTTY_PANE_ID
  if not (exe and session and generation and pane_id) or session == '' or generation == '' then
    return nil, 'Missing named-session environment from laztty'
  end
  if not pane_id:match('^[0-9]+$') or (#pane_id > 1 and pane_id:sub(1, 1) == '0')
    or #pane_id > 20 or (#pane_id == 20 and pane_id > '18446744073709551615') then
    return nil, 'Invalid LAZTTY_PANE_ID in the named-session environment'
  end
  if vim.fn.executable(exe) ~= 1 then
    return nil, 'LAZTTY_EXE must reference an executable'
  end
  return {
    command = { exe, 'session', 'control', session, '--stdio', '--session-id', generation },
    pane_id = pane_id,
  }
end

local function stop_bridge(current, failure)
  if bridge == current then
    bridge = nil
    current.failure = failure
    pcall(vim.fn.chanclose, current.id, 'stdin')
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
  if #data == 1 and data[1] == '' then
    stop_bridge(current, 'laztty control output closed')
    return
  end
  if not pending or pending.line ~= nil or #data > 2 or (#data == 2 and data[2] ~= '') then
    stop_bridge(current, 'Unexpected output from laztty control helper')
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
  local current = { stderr = '' }
  last_attempt = current
  local ok, id = pcall(vim.fn.jobstart, target.command, {
    on_stdout = on_stdout,
    on_stderr = function(_, data)
      current.stderr = (current.stderr .. table.concat(data, '\n')):sub(-stderr_limit)
    end,
    on_exit = function(_, code)
      current.id = nil
      current.exit_code = code
      if bridge == current then
        bridge = nil
        current.failure = 'laztty control helper exited'
      end
    end,
  })
  if ok and id > 0 then
    current.id = id
    bridge = current
  else
    current.failure = 'Could not start the laztty control helper'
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
    stop_bridge(current, 'Could not send a request to the laztty control helper')
    return false
  end

  -- The first reply also includes executable hashing and the pipe handshake.
  local timeout_ms = current.replied and response_timeout_ms or first_response_timeout_ms
  local ok, completed, reason = pcall(vim.wait, timeout_ms, function()
    return pending.line ~= nil or bridge ~= current
  end, 5)
  current.pending = nil
  if ok and completed and pending.line then
    local decoded, reply = pcall(vim.json.decode, pending.line)
    if decoded and type(reply) == 'table' then
      if type(reply.error) == 'string' then
        current.replied = true
        if bridge == current then
          current.failure = reply.error:sub(1, stderr_limit)
        end
        return false
      end
      local expected = replies[operation]
      if reply.result == expected.result and type(reply[expected.field]) == 'boolean' then
        current.replied = true
        if bridge == current then
          current.failure = nil
        end
        return reply[expected.field]
      end
    end
  end

  -- Discard this stream so a delayed reply cannot satisfy the next request.
  local failure = 'Waiting for a laztty control reply was interrupted'
  if ok and reason == -1 then
    failure = ('Timed out waiting %d ms for a laztty control reply'):format(timeout_ms)
  elseif ok and completed then
    failure = 'Invalid laztty control reply'
  end
  stop_bridge(current, failure)
  return nil
end

-- laztty key functions read IS_NVIM to leave keys to Neovim. The next shell
-- prompt (OSC 133;A) also clears it if Neovim exits without VimLeavePre.
local function set_pane_marker(on)
  -- dHJ1ZQ== is "true". An empty value clears the marker.
  local sequence = ('\27]1337;SetUserVar=IS_NVIM=%s\7'):format(on and 'dHJ1ZQ==' or '')
  -- A marker that cannot be written must not break smart-splits setup.
  if vim.api.nvim_ui_send then
    pcall(vim.api.nvim_ui_send, sequence)
  else
    pcall(vim.fn.chansend, vim.v.stderr, sequence)
  end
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
  -- smart-splits may load after VimEnter, so mark the pane now as well.
  set_pane_marker(true)
  local group = vim.api.nvim_create_augroup('laztty_pane_marker', { clear = true })
  vim.api.nvim_create_autocmd('VimResume', {
    group = group,
    callback = function()
      set_pane_marker(true)
    end,
  })
  vim.api.nvim_create_autocmd({ 'VimSuspend', 'VimLeavePre' }, {
    group = group,
    callback = function()
      set_pane_marker(false)
    end,
  })
end

function M.health()
  local configured, issue = get_target()
  if not configured then
    vim.health.warn(issue)
    return
  end

  local current = last_attempt
  if not current then
    vim.health.info('laztty named session detected. Control helper is inactive.')
    return
  end
  if current.failure then
    vim.health.warn(current.failure)
  elseif current.replied then
    vim.health.ok('laztty control helper has replied')
  else
    vim.health.info('laztty control helper started. First reply pending.')
  end
  if current.exit_code then
    vim.health.info(('laztty control helper exit code %d'):format(current.exit_code))
  end
  local stderr = vim.trim(current.stderr)
  if stderr ~= '' then
    vim.health.info('Recent laztty stderr\n' .. stderr)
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
