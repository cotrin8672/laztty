local module = { action = {} }
local handlers = { ["gui-startup"] = {}, ["config-loaded"] = {} }

function module.config_builder()
  return {}
end

function module.font(family)
  assert(type(family) == "string" and family:match("%S"), "font expects a family name")
  return family
end

function module.on(event, handler)
  local callbacks = assert(handlers[event], "unsupported event: " .. tostring(event))
  assert(type(handler) == "function", "event handler must be a function")
  table.insert(callbacks, handler)
end

for _, name in ipairs({ "CopyTo", "PasteFrom" }) do
  module.action[name] = function(target)
    assert(target == "Clipboard", name .. " expects 'Clipboard'")
    return { kind = name }
  end
end
for _, name in ipairs({ "ScrollByPage", "ScrollByLine", "SendString" }) do
  module.action[name] = function(value)
    return { kind = name, value = value }
  end
end
function module.action.CloseCurrentPane(options)
  assert(type(options) == "table" and type(options.confirm) == "boolean",
    "CloseCurrentPane expects { confirm = true | false }")
  return { kind = "CloseCurrentPane", value = options.confirm }
end
function module.action.Search(source)
  assert(source == "CurrentSelectionOrEmptyString", "Search expects 'CurrentSelectionOrEmptyString'")
  return { kind = "Search" }
end
function module.action.ClearScrollback(target)
  assert(target == "ScrollbackOnly", "ClearScrollback expects 'ScrollbackOnly'")
  return { kind = "ClearScrollback" }
end
function module.action.SpawnCommandInNewWindow(command)
  return { kind = "SpawnCommandInNewWindow", value = command }
end
for _, name in ipairs({ "ShowLauncher", "SpawnWindow", "ReloadConfiguration", "DisableDefaultAssignment", "MinimizeWindow",
  "ToggleMaximizeWindow", "CopyOrInterrupt", "IncreaseFontSize", "DecreaseFontSize",
  "ResetFontSize", "ToggleFullScreen", "ToggleBackdrop", "ActivateCommandPalette", "ActivateCopyMode" }) do
  module.action[name] = { kind = name }
end

return module, function(config, startup)
  for _, handler in ipairs(handlers["config-loaded"]) do handler(config) end
  if startup then
    for _, handler in ipairs(handlers["gui-startup"]) do handler(config) end
  end
end
