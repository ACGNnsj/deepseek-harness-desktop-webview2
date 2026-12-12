# 只读统计 browser guest 目录与 dependencies 槽位 (文件数 + 逻辑字节口径, 不删不改)
$base = Join-Path $env:APPDATA 'dsh-tauri'
$script:totalFiles = 0
$script:totalBytes = [int64]0
function Measure-Tree([string]$Path) {
  if (-not (Test-Path $Path)) { Write-Output ('MISSING ' + $Path); return }
  $n = 0; $b = [int64]0
  foreach ($f in [System.IO.Directory]::EnumerateFiles($Path, '*', [System.IO.SearchOption]::AllDirectories)) {
    $n++; try { $b += [System.IO.FileInfo]::new($f).Length } catch {}
  }
  Write-Output ('{0} | files={1} | bytes={2} | MiB={3}' -f $Path, $n, $b, [Math]::Round($b / 1MB, 2))
  $script:totalFiles += $n; $script:totalBytes += $b
}
Write-Output '== browser guest (prod / dev 两处) ==' 
Measure-Tree (Join-Path $base 'browser')
Measure-Tree (Join-Path $base 'dev/browser')
Write-Output '== dependencies slots ==' 
$root = Join-Path $base 'dependencies'
$script:totalFiles = 0; $script:totalBytes = [int64]0
Get-ChildItem $root -Directory | Sort-Object Name | ForEach-Object { Measure-Tree $_.FullName }
Write-Output ('TOTAL | files={0} | bytes={1} | MiB={2}' -f $script:totalFiles, $script:totalBytes, [Math]::Round($script:totalBytes / 1MB, 2))
Write-Output '== pnpm slot breakdown ==' 
$script:totalFiles = 0; $script:totalBytes = [int64]0
Measure-Tree (Join-Path $root 'pnpm/bin')
Measure-Tree (Join-Path $root 'pnpm/dist')
Get-ChildItem (Join-Path $root 'pnpm') -File | ForEach-Object { Write-Output ('pnpm/' + $_.Name + ' | bytes=' + $_.Length) }
Write-Output '== hidden staging/backup leftovers ==' 
$h = @(Get-ChildItem $root -Force | Where-Object { $_.Name -like '.*' })
Write-Output ('hiddenEntries=' + $h.Count)
$h | ForEach-Object { Write-Output $_.Name }
