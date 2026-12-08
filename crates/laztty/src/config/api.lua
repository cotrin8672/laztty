local module = { action = {} }

function module.config_builder()
  return {}
end

function module.font(family)
  assert(type(family) == 'string' and family:match('%S'), 'font expects a family name')
  return family
end

module.action.SpawnTab = { kind = 'SpawnTab' }
module.action.ReloadConfiguration = { kind = 'ReloadConfiguration' }

function module.action.SplitPane(options)
  assert(type(options) == 'table' and options.direction, 'SplitPane expects a direction')
  return { kind = 'SplitPane', value = options.direction }
end

return module
