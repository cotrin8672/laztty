-- Optional Program Resume Protocol sender. Keep the key local to this instance.
local M = {}
local uv = vim.uv
local group

local function has_tui()
  return vim.iter(vim.api.nvim_list_uis()):any(function(ui) return ui.stdout_tty end)
end

local function send(key, fields)
  local body = ('pid=%d:time=%d:%s'):format(vim.fn.getpid(), os.time(), fields)
  local mac = vim.fn.sha256(body .. ':' .. key)
  local frame = '\27]7577;' .. body .. ':mac=' .. mac .. '\7'
  -- OSC 7577 requires at least 2048 bytes. laztty accepts 8192 including BEL.
  if #frame > 8192 then
    return false
  end
  if vim.api.nvim_ui_send then
    return pcall(vim.api.nvim_ui_send, frame)
  end
  -- Neovim 0.11, as in laztty.smart_splits.
  local ok, written = pcall(vim.fn.chansend, vim.v.stderr, frame)
  return ok and written == #frame
end

local function remove(dir)
  uv.fs_unlink(vim.fs.joinpath(dir, 'pending.vim'))
  uv.fs_unlink(vim.fs.joinpath(dir, 'session.vim'))
  uv.fs_rmdir(dir)
end

local function collect(root)
  local cutoff = os.time() - 30 * 86400
  for name, kind in vim.fs.dir(root) do
    local pid = name:match('^nvim%-(%d+)%-%w%w%w%w%w%w$')
    if kind == 'directory' and pid then
      local dir = vim.fs.joinpath(root, name)
      local info = uv.fs_lstat(dir)
      if info and info.type == 'directory' and info.mtime.sec < cutoff then
        -- Signal 0 only checks liveness. Keep the files if the PID was reused
        -- or if we cannot establish whether this editor is still running.
        local _, _, code = uv.kill(tonumber(pid), 0)
        if code == 'ESRCH' then
          remove(dir)
        end
      end
    end
  end
end

local function sessionoptions(value)
  vim.api.nvim_cmd({
    cmd = 'set', args = { 'sessionoptions=' .. value }, mods = { noautocmd = true },
  }, {})
end

local function save(path, temp)
  local previous, options = vim.v.this_session, vim.o.sessionoptions
  local ok = pcall(function()
    -- Do not capture terminal commands, options, mappings or global variables.
    sessionoptions('blank,buffers,curdir,folds,help,tabpages,winsize')
    vim.api.nvim_cmd({
      cmd = 'mksession', args = { temp }, bang = true,
      mods = { silent = true, noautocmd = true }, magic = { file = false },
    }, {})
  end)
  vim.v.this_session = previous
  sessionoptions(options)
  if ok and uv.fs_rename(temp, path) then
    return true
  end
  uv.fs_unlink(temp)
  return false
end

function M.setup()
  local key = vim.env.OSC7577_TOKEN
  if not key or key == '' or group then
    return
  end
  vim.env.OSC7577_TOKEN = nil
  group = vim.api.nvim_create_augroup('LazttyResume', { clear = true })
  local dir, path, temp, scheduled, quitting, reported
  local function clear()
    if reported and has_tui() and send(key, 'clear=1') then
      reported = false
    end
    return not reported
  end

  local function report()
    local cwd = vim.fn.getcwd()
    if not save(path, temp) then
      return false
    end
    local encode = vim.base64.encode
    return send(key, 'argv=' .. encode('nvim') .. ',' .. encode('-S') .. ','
      .. encode(path) .. ':cwd=' .. encode(cwd))
  end

  local function update()
    scheduled = false
    if quitting or vim.v.exiting ~= vim.NIL or not has_tui() then
      return
    end
    if not dir then
      local root = vim.fs.joinpath(vim.fn.stdpath('state'), 'laztty', 'resume')
      vim.fn.mkdir(root, 'p', 448)
      collect(root)
      dir = assert(uv.fs_mkdtemp(vim.fs.joinpath(root, 'nvim-' .. vim.fn.getpid() .. '-XXXXXX')))
      path = vim.fs.joinpath(dir, 'session.vim')
      temp = vim.fs.joinpath(dir, 'pending.vim')
    end
    local ok, sent = pcall(report)
    if ok and sent then
      reported = true
    else
      -- The old cwd may now point at a different session. Keep reported
      -- set if the clear also fails, so normal exit can retry it.
      clear()
    end
  end

  local function schedule()
    if vim.v.vim_did_enter == 1 and not scheduled and not quitting then
      scheduled = true
      vim.defer_fn(function() pcall(update) end, 200)
    end
  end
  vim.api.nvim_create_autocmd({
    'BufEnter', 'BufWritePost', 'BufDelete', 'WinClosed', 'TabClosed', 'DirChanged', 'FocusLost',
  }, { group = group, callback = schedule })
  if vim.v.vim_did_enter == 1 then
    schedule()
  else
    vim.api.nvim_create_autocmd('VimEnter', {
      group = group, once = true, callback = function() pcall(update) end,
    })
  end

  if vim.v.exitreason == nil then
    -- 0.11 lacks v:exitreason, and :cquit skips ExitPre. Require an explicit
    -- quit instead of inferring intent from a nonzero status.
    local function leaving()
      quitting = true
      vim.schedule(function() quitting = false end) -- A failed :quit can return.
    end
    vim.api.nvim_create_autocmd('ExitPre', { group = group, callback = leaving })
    vim.api.nvim_create_autocmd('CmdlineLeave', {
      group = group, pattern = ':',
      callback = function()
        local line = vim.fn.getcmdline()
        if not vim.v.event.abort and line:find('cq', 1, true) then
          local ok, cmd = pcall(vim.api.nvim_parse_cmd, line, {})
          if ok and cmd.cmd == 'cquit' then leaving() end
        end
      end,
    })
  end
  vim.api.nvim_create_autocmd('VimLeave', {
    group = group,
    callback = function()
      if dir and (quitting or vim.v.exitreason == 'quit') and vim.v.dying == 0
        and vim.v.exiting ~= vim.NIL and clear() then
        remove(dir)
      end
    end,
  })
end

return M
