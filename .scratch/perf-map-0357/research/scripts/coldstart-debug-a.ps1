$ErrorActionPreference = 'Continue'
$base = 'D:\webstorm\deepseek-harness-desktop\.scratch\perf-map-0357\baselines\20261213-coldstart-debugA'
$exe = 'D:\webstorm\deepseek-harness-desktop\apps\desktop\src-tauri\target\debug\deepseek-harness-desktop.exe'
New-Item -ItemType Directory -Force -Path $base | Out-Null
for ($i = 1; $i -le 10; $i++) {
  $rn = 'run-{0:D2}' -f $i
  $homeDir = Join-Path $base $rn
  New-Item -ItemType Directory -Force -Path $homeDir | Out-Null
  $env:DSH_E2E_HOME = $homeDir
  $env:TAURI_WEBDRIVER_PORT = '31001'
  $out = Join-Path $homeDir 'stdout.txt'
  $err = Join-Path $homeDir 'stderr.txt'
  $p = Start-Process -FilePath $exe -PassThru -RedirectStandardOutput $out -RedirectStandardError $err
  $log = Join-Path $homeDir 'app-data\dev\logs\desktop.log'
  $ok = $false
  for ($w = 0; $w -lt 90; $w++) {
    Start-Sleep -Seconds 1
    if ((Test-Path $log) -and (Select-String -Path $log -SimpleMatch 'context_ready' -Quiet)) { $ok = $true; break }
    if ($p.HasExited) { break }
  }
  $state = if ($ok) { 'ok' } else { 'timeout-or-exit' }
  "run=$rn pid=$($p.Id) state=$state" | Out-File -Append -Encoding utf8 (Join-Path $base 'progress.txt')
  if (-not $p.HasExited) { Stop-Process -Id $p.Id -ErrorAction SilentlyContinue }
  Start-Sleep -Seconds 2
}
'DONE' | Out-File -Append -Encoding utf8 (Join-Path $base 'progress.txt')
