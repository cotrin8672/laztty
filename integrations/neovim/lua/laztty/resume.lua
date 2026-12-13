-- Optional Program Resume Protocol sender. Keep the key local to this instance.
local M = {}
local uv = vim.uv
local group

local function send(key, fields)
  local body = ('pid=%d:time=%d:%s'):format(vim.fn.getpid(), os.time(), fields)
  local mac = vim.fn.sha256(body .. ':' .. key)
  local frame = '\27]7577;' .. body .. ':mac=' .. mac .. '\7'
  if #frame > 8192 then
    return false
  end
  if vim.api.nvim_ui_send then
    return pcall(vim.api.nvim_ui_send, frame)
  end
  -- Neovim 0.11, as in laztty.smart_splits.
  local ok, written = pcall(vim.fn.chansend, vim.v.stderr, frame)
  return ok and written > 0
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

local function save(path, temp)
  local previous, options = vim.v.this_session, vim.o.sessionoptions
  local ok = pcall(function()
    -- Do not capture terminal commands, options, mappings or global variables.
    vim.cmd('noautocmd set sessionoptions=blank,buffers,curdir,folds,help,tabpages,winsize')
    vim.api.nvim_cmd({
      cmd = 'mksession', args = { temp }, bang = true,
      mods = { silent = true, noautocmd = true }, magic = { file = false },
    }, {})
  end)
  vim.v.this_session = previous
  vim.cmd('noautocmd set sessionoptions=' .. options)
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
  local function update()
    scheduled = false
    if quitting or vim.v.exiting ~= vim.NIL then
      return
    end
    if not dir then
      if not vim.iter(vim.api.nvim_list_uis()):any(function(ui) return ui.stdout_tty end) then
        return
      end
      local root = vim.fs.joinpath(vim.fn.stdpath('state'), 'laztty', 'resume')
      vim.fn.mkdir(root, 'p', 448)
      collect(root)
      dir = assert(uv.fs_mkdtemp(vim.fs.joinpath(root, 'nvim-' .. vim.fn.getpid() .. '-XXXXXX')))
      path = vim.fs.joinpath(dir, 'session.vim')
      temp = vim.fs.joinpath(dir, 'pending.vim')
    end
    local cwd = vim.fn.getcwd()
    if save(path, temp) then
      local encode = vim.base64.encode
      reported = send(key, 'argv=' .. encode('nvim') .. ',' .. encode('-S') .. ','
        .. encode(path) .. ':cwd=' .. encode(cwd)) or reported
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

  vim.api.nvim_create_autocmd('ExitPre', {
    group = group,
    callback = function()
      quitting = true
      -- A failed :quit can return control to the editor.
      vim.schedule(function() quitting = false end)
    end,
  })
  vim.api.nvim_create_autocmd('VimLeave', {
    group = group,
    callback = function()
      if quitting and vim.v.dying == 0 and vim.v.exiting == 0 and dir then
        if not reported or send(key, 'clear=1') then
          remove(dir)
        end
      end
    end,
  })
end

return M
