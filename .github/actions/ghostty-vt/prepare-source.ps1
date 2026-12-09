param(
    [Parameter(Mandatory)][string]$Root,
    [switch]$Describe,
    [switch]$AsJson
)

$ErrorActionPreference = 'Stop'
# libghostty-vt 1.0.2 is tag vt-1.0.2 (573c4a21e02311ae87844af26b6a7a179f82858e),
# the revision libghostty-rs 89a9fb1 pins. Its deps tarball supports Zig --system.
$version = '1.0.2'
$sourceSha = '1dcafa8a3357f3a6bbf4f2696e61de611400c5469518716793dfffd35f008b3e'
$depsSha = 'c56156dbea82fdf71f13bf0d704cdf4393b6a04208d7f9691e0d7f60c7f9ca4d'
$rootPath = [IO.Path]::GetFullPath($Root)
$downloads = Join-Path $rootPath 'laztty-downloads'
$sourceArchive = Join-Path $downloads "libghostty-vt-$version.tar.gz"
$depsArchive = Join-Path $downloads "libghostty-vt-$version-deps.tar.gz"
if ($Describe) {
    return @{
        version = $version
        sourceSha = $sourceSha
        depsSha = $depsSha
        sourceArchive = $sourceArchive
        depsArchive = $depsArchive
    }
}

$patches = @(Join-Path $PSScriptRoot 'kitty-text-sizing.patch')
if ($IsWindows) { $patches += Join-Path $PSScriptRoot 'windows-kitty-shared-memory.patch' }
$identity = "$sourceSha-$depsSha"
foreach ($patch in $patches) { $identity += "-$((Get-FileHash -LiteralPath $patch).Hash)" }
$revision = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData(
    [Text.Encoding]::UTF8.GetBytes($identity)
))
$tree = Join-Path $rootPath "libghostty-vt-source-$version-$($revision.Substring(0, 16))"
$source = Join-Path $tree "libghostty-vt-$version"
$deps = Join-Path $tree "libghostty-vt-$version-deps"
if (-not (Test-Path -LiteralPath $tree -PathType Container)) {
    $curl = if ($IsWindows) { 'curl.exe' } else { 'curl' }
    $tar = if ($IsWindows) { 'tar.exe' } else { 'tar' }
    function Get-VerifiedArchive($Url, $Archive, $Sha256) {
        if ((Test-Path -LiteralPath $Archive -PathType Leaf) -and
            (Get-FileHash -LiteralPath $Archive -Algorithm SHA256).Hash -eq $Sha256) {
            return
        }
        $pending = "$Archive.$([Guid]::NewGuid()).tmp"
        try {
            & $curl --fail --silent --show-error --location --retry 3 --retry-all-errors --speed-limit 1024 --speed-time 60 --output $pending $Url
            if ($LASTEXITCODE -ne 0) { throw "Unable to download $Url" }
            if ((Get-FileHash -LiteralPath $pending -Algorithm SHA256).Hash -ne $Sha256) {
                throw "SHA-256 mismatch for $Archive"
            }
            [IO.File]::Move($pending, $Archive, $true)
        } finally {
            [IO.File]::Delete($pending)
        }
    }

    New-Item -ItemType Directory -Path $downloads -Force | Out-Null
    $release = "https://release.files.ghostty.org/libghostty-vt/$version"
    Get-VerifiedArchive "$release/libghostty-vt-$version.tar.gz" $sourceArchive $sourceSha
    Get-VerifiedArchive "$release/libghostty-vt-$version-deps.tar.gz" $depsArchive $depsSha
    $stage = Join-Path $rootPath "libghostty-vt-stage-$([Guid]::NewGuid())"
    New-Item -ItemType Directory -Path $stage | Out-Null
    try {
        foreach ($archive in $sourceArchive, $depsArchive) {
            & $tar -xf $archive -C $stage
            if ($LASTEXITCODE -ne 0) { throw "Unable to unpack $archive" }
        }
        $stagedSource = Join-Path $stage "libghostty-vt-$version"
        if ((Get-Content -Raw -LiteralPath (Join-Path $stagedSource 'LIB_VERSION')).Trim() -cne $version) {
            throw "The source tarball is not libghostty-vt $version."
        }
        # The local cache can be under the laztty worktree. Apply paths
        # relative to the extracted Ghostty tarball.
        $previousCeiling = $env:GIT_CEILING_DIRECTORIES
        $env:GIT_CEILING_DIRECTORIES = $stage
        try {
            foreach ($patch in $patches) {
                & git -C $stagedSource apply --no-index $patch
                if ($LASTEXITCODE -ne 0) { throw "Unable to apply the Ghostty patch $patch." }
            }
        } finally {
            $env:GIT_CEILING_DIRECTORIES = $previousCeiling
        }
        try {
            [IO.Directory]::Move($stage, $tree)
        } catch [IO.IOException] {
            if (-not (Test-Path -LiteralPath $tree -PathType Container)) { throw }
        }
    } finally {
        if (Test-Path -LiteralPath $stage) {
            $resolvedStage = (Resolve-Path -LiteralPath $stage).ProviderPath
            if ([IO.Path]::GetDirectoryName($resolvedStage) -ne [IO.Path]::TrimEndingDirectorySeparator($rootPath)) {
                throw "Build staging directory moved outside $rootPath."
            }
            Remove-Item -LiteralPath $resolvedStage -Recurse -Force
        }
    }
}

$inputs = @{ source = $source; deps = $deps }
if ($AsJson) { return $inputs | ConvertTo-Json -Compress }
return $inputs
