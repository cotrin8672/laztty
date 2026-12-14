# Run only the bucket/install checks from test_scoop_package.py in a fresh pwsh.
# Scoop's shims use the user registry even when SCOOP itself is isolated.
param([string]$Script)

$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath("$PSScriptRoot\..\target\scoop")
if ($env:SCOOP -ne $root -or $Script -ne "$root\apps\scoop\current\bin\scoop.ps1") {
    throw 'Expected the isolated Scoop checkout'
}

function Get-TestEnvironmentVariable([string]$Name, [switch]$Global) {
    [Environment]::GetEnvironmentVariable($Name, 'Process')
}
function Set-TestEnvironmentVariable([string]$Name, [string]$Value, [switch]$Global) {
    [Environment]::SetEnvironmentVariable($Name, $Value, 'Process')
}
function Get-TestShortcutFolder {
    [IO.Directory]::CreateDirectory("$env:SCOOP\start-menu").FullName
}

# The pinned Scoop entry point preserves read-only aliases across its script scopes.
Set-Alias -Name Get-EnvVar -Value Get-TestEnvironmentVariable -Option ReadOnly,AllScope
Set-Alias -Name Set-EnvVar -Value Set-TestEnvironmentVariable -Option ReadOnly,AllScope
Set-Alias -Name shortcut_folder -Value Get-TestShortcutFolder -Option ReadOnly,AllScope
& $Script @args
