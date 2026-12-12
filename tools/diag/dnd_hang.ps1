# Temporary diagnostics: run the instrumented laztty test binary repeatedly and dump every
# thread's stack when a run stalls. Not for merge.
param([string]$Exe, [int]$Workers = 3, [int]$Minutes = 32, [int]$StallSeconds = 100)
$cdb = 'C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\cdb.exe'
Write-Output "cdb present: $(Test-Path $cdb)"
$out = Join-Path $env:RUNNER_TEMP 'dnd-diag'
New-Item -ItemType Directory -Force -Path $out | Out-Null
$deadline = (Get-Date).AddMinutes($Minutes)
$runs = @{}
$n = 0
$stalls = 0
function Start-Run {
  $script:n++
  $log = Join-Path $out "run-$($script:n).log"
  $p = Start-Process -FilePath $Exe -ArgumentList '--test-threads=8' -RedirectStandardOutput $log -RedirectStandardError "$log.err" -PassThru -NoNewWindow
  $script:runs[$p.Id] = @{ Proc = $p; Start = Get-Date; Log = $log; N = $script:n }
}
for ($i = 0; $i -lt $Workers; $i++) { Start-Run }
while ($runs.Count -gt 0) {
  Start-Sleep -Seconds 2
  foreach ($id in @($runs.Keys)) {
    $r = $runs[$id]
    if ($r.Proc.HasExited) {
      $secs = [int]((Get-Date) - $r.Start).TotalSeconds
      $res = (Select-String -Path $r.Log -Pattern '^test result:' | Select-Object -Last 1).Line
      Write-Output "run $($r.N): exit $($r.Proc.ExitCode) in ${secs}s $res"
      $runs.Remove($id)
      if ((Get-Date) -lt $deadline) { Start-Run }
      continue
    }
    if (((Get-Date) - $r.Start).TotalSeconds -gt $StallSeconds) {
      $script:stalls++
      Write-Output "::warning::run $($r.N) (pid $id) stalled"
      Select-String -Path $r.Log -Pattern 'running for over' | ForEach-Object { Write-Output $_.Line }
      if (Test-Path $cdb) {
        & $cdb -pv -p $id -c '.symfix; .reload; ~*kn 60; q' 2>&1 | Select-String -NotMatch '^\s*$' | Select-Object -First 1500 | ForEach-Object { Write-Output $_.Line }
      }
      Stop-Process -Id $id -Force -ErrorAction SilentlyContinue
      $runs.Remove($id)
      if ((Get-Date) -lt $deadline) { Start-Run }
    }
  }
}
Write-Output "runs: $n, stalls: $stalls"
