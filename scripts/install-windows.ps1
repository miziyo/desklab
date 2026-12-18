# Installs labdesk for the current Windows user and starts it at logon.
#
#   powershell -ExecutionPolicy Bypass -File scripts\install-windows.ps1 [-Project DIR ...] [-Model ID] [-NoStart]
#
# - Installs to %USERPROFILE%\.labdesk (bin\ holds the release binaries, so rebuilding never hits
#   a locked exe; the data folder is the same folder). Not %LOCALAPPDATA%: a packaged app such as
#   the Claude desktop app sees its own private copy of AppData, so an install run from its shell
#   went to a folder that does not exist at logon (found 2026-11-22).
# - The first time, it moves an older install from %LOCALAPPDATA%\labdesk (as this shell sees it):
#   big folders are copied while labdesk still runs, the rest (database included) after it stops.
#   The old folder is left as it is.
# - Writes start.cmd (server options, with --data-dir; log goes to server.log next to it).
# - Puts labdesk.vbs in the Startup folder. At logon it runs `labdesk.exe --supervise` with no
#   window; the supervisor runs start.cmd and starts labdesk again when it stops unexpectedly
#   (-NoWatchdog: run start.cmd directly, as before). See crates\server\src\supervise.rs.
# - Stops a running installed server first (new or old place), then starts the new one through
#   Explorer (unless -NoStart), as the logon start does: a child of this shell would stay in the
#   caller's job object and be killed when that app quits or updates.
# Run it again after each `cargo build --release` to update. Remove: delete the .vbs from the Startup folder.
# -Home, -OldHome and -StartupDir are for tests.

param(
    [string[]]$Project = @((Join-Path ([Environment]::GetFolderPath('Desktop')) 'Projects')),
    [string]$Model = '',
    [string]$ApprovalMode = 'write',
    [switch]$NoStart,
    [switch]$NoWatchdog,
    [string]$Home_ = (Join-Path $env:USERPROFILE '.labdesk'),
    [string]$OldHome = (Join-Path $env:LOCALAPPDATA 'labdesk'),
    [string]$StartupDir = ([Environment]::GetFolderPath('Startup'))
)
$ErrorActionPreference = 'Stop'

$repo = Split-Path -Parent $PSScriptRoot
$home_ = $Home_
$bin = Join-Path $home_ 'bin'
$exe = Join-Path $bin 'labdesk.exe'
$oldExe = Join-Path $OldHome 'bin\labdesk.exe'
$startCmd = Join-Path $home_ 'start.cmd'
$log = Join-Path $home_ 'server.log'
$vbs = Join-Path $StartupDir 'labdesk.vbs'
# The old PowerShell watchdog (before the supervisor was built in). Only stopped and removed.
$watchdog = Join-Path $home_ 'watchdog.ps1'

$built = Join-Path $repo 'target\release\labdesk.exe'
if (-not (Test-Path $built)) { throw "Build first: cargo build --release ($built not found)" }
$omp = (Get-Command omp -ErrorAction SilentlyContinue).Source
if (-not $omp) { $bunOmp = Join-Path $env:USERPROFILE '.bun\bin\omp.exe'; if (Test-Path $bunOmp) { $omp = $bunOmp } }
# Item 4-47: a new PC without OMP still gets labdesk; its settings find or install OMP later.
if (-not $omp) { $omp = 'omp'; Write-Warning 'omp not found: install it from labdesk settings (하네스 > 설치), then press 찾기' }
foreach ($p in $Project) { if (-not (Test-Path $p -PathType Container)) { throw "Project folder not found: $p" } }

# Move an older install once: only when the new place has no database yet.
$migrate = ($OldHome -ne $home_) -and (Test-Path (Join-Path $OldHome 'labdesk.db')) -and -not (Test-Path (Join-Path $home_ 'labdesk.db'))
$live = @('labdesk.db', 'labdesk.db-wal', 'labdesk.db-shm', 'watchdog.lock', 'server.log')
function Copy-Home([string[]]$exclude) {
    $a = @($OldHome, $home_, '/E', '/R:1', '/W:1', '/NFL', '/NDL', '/NJH', '/NJS', '/NP')
    if ($exclude) { $a += '/XF'; $a += $exclude }
    & robocopy @a | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "copy from $OldHome failed (robocopy $LASTEXITCODE)" }
}
if ($migrate) {
    Write-Host "moving $OldHome -> $home_ (first pass, labdesk still runs)"
    New-Item -ItemType Directory -Force -Path $home_ | Out-Null
    Copy-Home $live
}

# A research film being rendered: stop its renderer tree (node, Chrome, FFmpeg) too, or it
# runs on without the server.
$toolsRoot = Join-Path $env:USERPROFILE '.labdesk\tools'
Get-CimInstance Win32_Process -Filter "Name='node.exe'" |
    Where-Object { $_.CommandLine -and $_.CommandLine.Contains($toolsRoot.Replace('\', '/')) -or ($_.CommandLine -and $_.CommandLine.Contains($toolsRoot)) } |
    ForEach-Object { & taskkill /PID $_.ProcessId /T /F | Out-Null; Write-Host "stopped film renderer ($($_.ProcessId))" }

# Stop the supervisor first, or it starts the old server again while the copy runs.
$installed = @($exe, $oldExe)
Get-CimInstance Win32_Process -Filter "Name='labdesk.exe'" |
    Where-Object { $installed -contains $_.ExecutablePath -and $_.CommandLine -and $_.CommandLine.Contains('--supervise') } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force; Write-Host "stopped supervisor ($($_.ProcessId))" }
Get-CimInstance Win32_Process -Filter "Name='powershell.exe'" |
    Where-Object { $_.CommandLine -and $_.CommandLine.Contains($watchdog) } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force; Write-Host "stopped old watchdog ($($_.ProcessId))" }

# Stop the installed server (only those exes), so the copy can replace it.
Get-CimInstance Win32_Process -Filter "Name='labdesk.exe'" |
    Where-Object { $installed -contains $_.ExecutablePath } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force; Write-Host "stopped running labdesk ($($_.ProcessId))" }
# Item 4-52: the Codex bridge normally ends with the server; stop a leftover one so the copy can
# replace it (its codex app-server child ends with it).
$codexBridge = Join-Path $bin 'labdesk-codex.exe'
Get-CimInstance Win32_Process -Filter "Name='labdesk-codex.exe'" |
    Where-Object { $_.ExecutablePath -eq $codexBridge } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force; Write-Host "stopped Codex bridge ($($_.ProcessId))" }
Start-Sleep -Milliseconds 500

if ($migrate) {
    Write-Host 'moving: second pass (database and what changed)'
    Copy-Home @('watchdog.lock')
    Write-Host "moved; the old folder is left as it was: $OldHome"
}

New-Item -ItemType Directory -Force -Path $bin | Out-Null
foreach ($name in 'labdesk.exe', 'labdesk-import.exe', 'labdesk-pi.exe', 'labdesk-codex.exe', 'labdesk-claude.exe') {
    # The public tree has no labdesk-import (the Open-Science importer stays private).
    $src = Join-Path $repo "target\release\$name"
    if (($name -eq 'labdesk-import.exe') -and -not (Test-Path $src)) { continue }
    Copy-Item -Force $src (Join-Path $bin $name)
}

# Research film voice script (%USERPROFILE%\.labdesk\tools). The model and the other film tools
# are downloaded once; see notes\milestone-3-features.md (research film).
$tts = Join-Path $env:USERPROFILE '.labdesk\tools\tts'
New-Item -ItemType Directory -Force -Path $tts | Out-Null
Copy-Item -Force (Join-Path $repo 'tools\tts\*') $tts

Remove-Item -Force -ErrorAction SilentlyContinue $watchdog
Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $home_ 'watchdog.stop')

$args_ = @('--agent', "`"$omp`"", '--approval-mode', $ApprovalMode, '--data-dir', "`"$home_`"")
foreach ($p in $Project) { $args_ += @('--project', "`"$((Resolve-Path $p).Path)`"") }
if ($Model) { $args_ += @('--model', $Model) }
$cmd = @(
    '@echo off',
    'rem Written by scripts\install-windows.ps1. Edit there, not here.',
    "`"$exe`" $($args_ -join ' ') > `"$log`" 2>&1"
) -join "`r`n"
Set-Content -Path $startCmd -Value $cmd -Encoding ASCII

$run = if ($NoWatchdog) { "cmd /c `"`"$startCmd`"`"" } else { "`"`"$exe`"`" --supervise `"`"$home_`"`"" }
$vbsText = @(
    "' Starts labdesk with no window. Written by scripts\install-windows.ps1.",
    "CreateObject(`"WScript.Shell`").Run `"$run`", 0, False"
) -join "`r`n"
New-Item -ItemType Directory -Force -Path $StartupDir | Out-Null
Set-Content -Path $vbs -Value $vbsText -Encoding ASCII

Write-Host "installed: $exe"
Write-Host "options:   $startCmd"
Write-Host "autostart: $vbs"
if (-not $NoStart) {
    # Explorer opens the .vbs as the logon start does: outside this shell's job object and with
    # the real (not a packaged app's private) view of the user's folders.
    Start-Process -FilePath (Join-Path $env:SystemRoot 'explorer.exe') -ArgumentList "`"$vbs`""
    $want = if ($NoWatchdog) { $exe } else { '--supervise' }
    $up = $false
    for ($i = 0; $i -lt 30 -and -not $up; $i++) {
        Start-Sleep -Milliseconds 500
        $up = [bool](Get-CimInstance Win32_Process -Filter "Name='labdesk.exe'" |
            Where-Object { $_.ExecutablePath -eq $exe -and $_.CommandLine -and $_.CommandLine.Contains($want) })
    }
    if ($up) { Write-Host "started; log: $log" } else { Write-Warning "labdesk did not start within 15 s; see $log" }
}
