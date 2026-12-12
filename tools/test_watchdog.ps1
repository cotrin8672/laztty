# Stops a Cargo test binary that runs far longer than any test binary should, after
# recording every thread's stack, so a stalled test fails the job in minutes instead of
# holding it until the job timeout. Runs beside `cargo test` until the stop file appears.
param(
  [Parameter(Mandatory)] [string]$Log,
  [Parameter(Mandatory)] [string]$Stop,
  [int]$LimitSeconds = 300
)
$ErrorActionPreference = 'Continue'
$target = [IO.Path]::GetFullPath($env:CARGO_TARGET_DIR)
$cdb = 'C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\cdb.exe'
$handled = @{}
while (-not (Test-Path -LiteralPath $Stop)) {
  Start-Sleep -Seconds 5
  $now = Get-Date
  Get-Process -ErrorAction SilentlyContinue | Where-Object {
    $_.Path -and $_.Path.StartsWith($target, [StringComparison]::OrdinalIgnoreCase) -and
    $_.ProcessName -notlike 'build-script-*' -and -not $handled.ContainsKey($_.Id) -and
    ($now - $_.StartTime).TotalSeconds -gt $LimitSeconds
  } | ForEach-Object {
    $handled[$_.Id] = $true
    $seconds = [int]($now - $_.StartTime).TotalSeconds
    Add-Content -LiteralPath $Log "::error::$($_.ProcessName) (pid $($_.Id)) ran for ${seconds}s, over the ${LimitSeconds}s limit. Its threads follow, then it is stopped."
    if (Test-Path -LiteralPath $cdb) {
      # Two samples show whether a thread is blocked or still running.
      foreach ($sample in 1, 2) {
        Add-Content -LiteralPath $Log "---- sample $sample"
        # The symbol path goes in -y: after .sympath, cdb takes the rest of -c as the path.
        & $cdb -pv -p $_.Id -y "srv*;$(Split-Path -Parent $_.Path)" -c '.reload; !runaway 7; ~*kn 40; q' 2>&1 |
          Select-String -NotMatch -Pattern '^\s*$|NatVis|Debugger Extensions|Repository|checksum|NuGet|Nuget|^\s+\w+ : (true|false)$|-- Configuring' |
          Select-Object -First 1500 | ForEach-Object { Add-Content -LiteralPath $Log $_.Line }
        if ($sample -eq 1) { Start-Sleep -Seconds 15 }
      }
    }
    Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
  }
}
