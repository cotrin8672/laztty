# Temporary diagnostics: run the instrumented workspace tests the way the coverage job does,
# again and again, and dump the laztty test process when the drag-and-drop test stalls.
# Not for merge.
param([int]$Minutes = 34)
$cdb = 'C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\cdb.exe'
$deps = Join-Path $env:CARGO_TARGET_DIR 'debug\deps'
$out = Join-Path $env:RUNNER_TEMP 'dnd-diag'
New-Item -ItemType Directory -Force -Path $out | Out-Null
$deadline = (Get-Date).AddMinutes($Minutes)
$iteration = 0
$stalls = 0
function Dump($procId, $label) {
  Write-Output "---- ${label}: cdb dump of pid $procId"
  & $cdb -pv -p $procId -c ".sympath srv*;$deps; .reload /f; !runaway 7; ~*kn 40; q" 2>&1 |
    Select-String -Pattern '^\s*$|NatVis|Debugger Extensions|Repository|checksum' -NotMatch |
    Select-Object -First 1200 | ForEach-Object { $_.Line }
}
while ((Get-Date) -lt $deadline) {
  $iteration++
  $log = Join-Path $out "iteration-$iteration.log"
  $started = Get-Date
  $job = Start-Process -FilePath cargo -ArgumentList '+stable', 'test', '--locked', '--workspace' `
    -RedirectStandardOutput $log -RedirectStandardError "$log.err" -PassThru -NoNewWindow
  $dumped = $false
  while (-not $job.HasExited) {
    Start-Sleep -Seconds 3
    $text = Get-Content -Raw -LiteralPath $log -ErrorAction SilentlyContinue
    if (-not $dumped -and $text -match 'pre_sent_mime_data_is_reassembled_across_bounded_window_replies has been running') {
      $stalls++
      $dumped = $true
      Write-Output "::warning::iteration ${iteration}: the drag-and-drop test stalled"
      $proc = Get-Process | Where-Object { $_.ProcessName -like 'laztty-*' } | Sort-Object StartTime | Select-Object -First 1
      Get-Process | Where-Object { $_.ProcessName -like 'laztty-*' } | ForEach-Object { Write-Output "process $($_.Id) $($_.ProcessName) cpu=$($_.CPU) ws=$($_.WorkingSet64)" }
      Dump $proc.Id 'first'
      Start-Sleep -Seconds 20
      Write-Output "cpu after 20 s: $((Get-Process -Id $proc.Id).CPU)"
      Dump $proc.Id 'second'
      Stop-Process -Id $proc.Id -Force
    }
    if (((Get-Date) - $started).TotalMinutes -gt 12) {
      Write-Output "::warning::iteration $iteration ran over 12 minutes"
      Get-Content -LiteralPath $log | Select-String 'running for over' | ForEach-Object { $_.Line }
      Stop-Process -Id $job.Id -Force
      Get-Process | Where-Object { $_.ProcessName -like 'laztty-*' } | Stop-Process -Force
      break
    }
  }
  $secs = [int]((Get-Date) - $started).TotalSeconds
  $failed = (Select-String -LiteralPath $log -Pattern '^test .* FAILED$' | ForEach-Object { $_.Line }) -join '; '
  Write-Output "iteration ${iteration}: ${secs}s exit=$($job.ExitCode) failed=[$failed]"
}
Write-Output "iterations: $iteration, stalls: $stalls"
