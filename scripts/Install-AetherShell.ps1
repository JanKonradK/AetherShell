<#
.SYNOPSIS
    Installs AetherShell (`aether-shell.exe`) to `%LOCALAPPDATA%\Programs\AetherShell` with `.prev`
    rollback, an optional `HKCU\Run` autostart entry and Start Menu shortcuts.

.DESCRIPTION
    `-SourceDir` defaults to the folder holding `aether-shell.exe`: this script's folder or its parent
    (release zip), else `..\target\release` (source checkout). The Debloat / Restore / Uninstall
    scripts are copied to `<install dir>\scripts` so the launcher's `> debloat` command works.
    A Start Menu shortcut "AetherShell - Restore Windows" runs `aether-shell.exe --restore-taskbar`.
    `-NoAutostart` skips the `HKCU\Run` entry.

    `-Build` (source checkout only) runs `cargo build --release -p aether-shell --locked` first, so
    the installed binary always matches the sources. Without it, installing from `target\release`
    warns when any `crates\**\*.rs` file is newer than the binary.

    The optional elevated RTSS helper is never placed in a user-writable folder. With an elevated
    PowerShell, `-IncludeElevated` copies it to `%ProgramFiles%\AetherShell\aether-elevated.exe`
    (admin-only ACL) and `-RegisterElevatedTask` additionally registers `\AetherShell\ElevatedHelper`
    (at logon, highest run level) whose DACL lets `-TaskUser` start it from Medium IL without UAC.
    `-UninstallElevated` removes the task and the Program Files copy. Any `%LOCALAPPDATA%` helper copy
    is always deleted.
#>
[CmdletBinding()]
param(
    [string]$SourceDir = '',
    [switch]$NoLaunch,
    [switch]$NoAutostart,
    [switch]$Rollback,
    [switch]$IncludeElevated,
    [switch]$RegisterElevatedTask,
    [switch]$UninstallElevated,
    [switch]$Build,
    [string]$TaskUser = "$env:USERDOMAIN\$env:USERNAME"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$repoManifest = Join-Path $repoRoot 'Cargo.toml'
$releaseDir = Join-Path $repoRoot 'target\release'
if ($env:CARGO_TARGET_DIR) { $releaseDir = Join-Path $env:CARGO_TARGET_DIR 'release' }

if ($Build) {
    if ($Rollback) { throw '-Build and -Rollback cannot be combined.' }
    if (-not (Test-Path -LiteralPath $repoManifest)) {
        throw "-Build needs a source checkout: $repoManifest not found. Run this script from the repository's scripts folder, or install a release zip without -Build."
    }
    Write-Host "Building aether-shell (release) in $repoRoot ..." -ForegroundColor Cyan
    Push-Location -LiteralPath $repoRoot
    try {
        & cargo build --release -p aether-shell --locked
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release -p aether-shell --locked failed (exit code $LASTEXITCODE)." }
    } finally {
        Pop-Location
    }
    if (-not $SourceDir) { $SourceDir = $releaseDir }
}

if (-not $SourceDir) {
    $candidates = @($PSScriptRoot, (Split-Path -Parent $PSScriptRoot), (Join-Path $PSScriptRoot '..\target\release'))
    $SourceDir = $candidates | Where-Object { Test-Path -LiteralPath (Join-Path $_ 'aether-shell.exe') } | Select-Object -First 1
    if (-not $SourceDir) { $SourceDir = Join-Path $PSScriptRoot '..\target\release' }
}
$SourceDir = [System.IO.Path]::GetFullPath($SourceDir)

$installDir  = Join-Path $env:LOCALAPPDATA 'Programs\AetherShell'
$prevDir     = Join-Path $installDir '.prev'
$runKeyPath  = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$backupNames = @('aether-shell.exe', 'aether-lens.exe')
$installedShell = Join-Path $installDir 'aether-shell.exe'

$elevDir      = Join-Path $env:ProgramFiles 'AetherShell'
$elevExe      = Join-Path $elevDir 'aether-elevated.exe'
$taskFolder   = '\AetherShell'
$taskPath     = '\AetherShell\'
$taskName     = 'ElevatedHelper'

function Test-IsAdmin {
    $id = [System.Security.Principal.WindowsIdentity]::GetCurrent()
    (New-Object System.Security.Principal.WindowsPrincipal($id)).IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Get-UserSid([string]$Account) {
    (New-Object System.Security.Principal.NTAccount($Account)).Translate([System.Security.Principal.SecurityIdentifier]).Value
}

# aether-shell.exe path of $TaskUser (their profile may differ from the elevating admin's).
function Get-TaskUserShellPath([string]$Sid) {
    $userProfile = Get-CimInstance -ClassName Win32_UserProfile -Filter "SID='$Sid'" -ErrorAction SilentlyContinue
    if ($userProfile -and $userProfile.LocalPath) {
        return (Join-Path $userProfile.LocalPath 'AppData\Local\Programs\AetherShell\aether-shell.exe')
    }
    $installedShell
}

function Stop-ElevatedTask {
    $task = Get-ScheduledTask -TaskPath $taskPath -TaskName $taskName -ErrorAction SilentlyContinue
    if ($task) {
        Stop-ScheduledTask -TaskPath $taskPath -TaskName $taskName -ErrorAction SilentlyContinue
    }
    foreach ($p in @(Get-Process -Name 'aether-elevated' -ErrorAction SilentlyContinue)) {
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    }
    Start-Sleep -Milliseconds 250
    $task
}

function Remove-UserHelperCopies {
    foreach ($stale in @((Join-Path $installDir 'aether-elevated.exe'), (Join-Path $prevDir 'aether-elevated.exe'))) {
        if (Test-Path -LiteralPath $stale) {
            try {
                Remove-Item -LiteralPath $stale -Force
            } catch {
                Write-Warning "Could not delete user-writable helper copy $stale (still running elevated?): $($_.Exception.Message)"
            }
        }
    }
}

function Install-ElevatedHelper([string]$Source, [bool]$Register) {
    if (-not (Test-IsAdmin)) {
        Write-Warning 'Elevated helper install needs an elevated PowerShell (Run as administrator); skipped.'
        return
    }
    if (-not (Test-Path -LiteralPath $Source)) {
        Write-Warning "Elevated helper binary not found: $Source; skipped."
        return
    }
    $null = Stop-ElevatedTask
    New-Item -ItemType Directory -Path $elevDir -Force | Out-Null
    Copy-Item -LiteralPath $Source -Destination $elevExe -Force
    Write-Host "Installed elevated helper to $elevExe" -ForegroundColor Green
    if (-not $Register) { return }

    $userSid = Get-UserSid $TaskUser
    $shellPath = Get-TaskUserShellPath $userSid
    $action = New-ScheduledTaskAction -Execute $elevExe -Argument "--shell `"$shellPath`""
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $TaskUser
    $principal = New-ScheduledTaskPrincipal -UserId $TaskUser -LogonType Interactive -RunLevel Highest
    $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew `
        -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
    Register-ScheduledTask -TaskPath $taskPath -TaskName $taskName -Action $action -Trigger $trigger `
        -Principal $principal -Settings $settings -Force | Out-Null

    # Elevated-registered tasks only grant the user read access; add GRGX so a Medium-IL
    # `schtasks /Run /TN \AetherShell\ElevatedHelper` succeeds without UAC (0x10 = TASK_DONT_ADD_PRINCIPAL_ACE).
    $svc = New-Object -ComObject Schedule.Service
    $svc.Connect()
    $t = $svc.GetFolder($taskFolder).GetTask($taskName)
    $ace = "(A;;GRGX;;;$userSid)"
    $sddl = $t.GetSecurityDescriptor(4)
    if ($sddl -notlike "*$ace*") {
        $t.SetSecurityDescriptor($sddl + $ace, 0x10)
    }

    Start-ScheduledTask -TaskPath $taskPath -TaskName $taskName
    Write-Host "Registered and started $taskPath$taskName for $TaskUser (caller: $shellPath)" -ForegroundColor Green
}

# Debloat / Restore / Uninstall next to the exe so `> debloat` and recovery work on any PC.
function Copy-InstallScripts {
    $dst = Join-Path $installDir 'scripts'
    New-Item -ItemType Directory -Path $dst -Force | Out-Null
    foreach ($name in @('Install-AetherShell.ps1', 'Uninstall-AetherShell.ps1', 'Debloat-Windows11.ps1', 'Restore-Windows11.ps1')) {
        $src = Join-Path $PSScriptRoot $name
        $target = Join-Path $dst $name
        if (-not (Test-Path -LiteralPath $src)) {
            Write-Warning "Script not found, not copied: $src"
        } elseif ([System.IO.Path]::GetFullPath($src) -ne [System.IO.Path]::GetFullPath($target)) {
            Copy-Item -LiteralPath $src -Destination $target -Force
        }
    }
}

function New-Shortcut([string]$Path, [string]$Target, [string]$Arguments, [string]$Description) {
    $wsh = New-Object -ComObject WScript.Shell
    $lnk = $wsh.CreateShortcut($Path)
    $lnk.TargetPath = $Target
    $lnk.Arguments = $Arguments
    $lnk.WorkingDirectory = $installDir
    $lnk.IconLocation = if ($Arguments -eq '') { "$installDir\Snow.ico,0" } else { "$Target,0" }
    $lnk.Description = $Description
    $lnk.Save()
}

# Start Menu: launch + guaranteed taskbar recovery. The em dash is built at runtime because
# PowerShell 5.1 reads BOM-less scripts as ANSI.
function Install-StartMenuShortcuts {
    $programs = [Environment]::GetFolderPath('Programs')
    $dash = [char]0x2014
    New-Shortcut (Join-Path $programs 'Snow.lnk') $installedShell '' 'Snow desktop shell'
    New-Shortcut (Join-Path $programs "Snow $dash Restore Windows.lnk") $installedShell '--restore-taskbar' `
        'Restore the Windows taskbar and undo Snow desktop changes'
    foreach ($name in 'AetherShell.lnk', "AetherShell $dash Restore Windows.lnk") {
        $old = Join-Path $programs $name
        if ((Test-Path -LiteralPath $old) -and ((New-Object -ComObject WScript.Shell).CreateShortcut($old).TargetPath -eq $installedShell)) {
            Remove-Item -LiteralPath $old
        }
    }
}

function Stop-AllRoles {
    foreach ($procName in @('aether-shell', 'aether-lens')) {
        $procs = @(Get-Process -Name $procName -ErrorAction SilentlyContinue)
        foreach ($p in $procs) {
            try {
                if ($p.MainWindowHandle -ne 0) {
                    $null = $p.CloseMainWindow()
                }
            } catch {}
        }
    }
    $deadline = (Get-Date).AddSeconds(5)
    while ((Get-Date) -lt $deadline) {
        $alive = @(Get-Process -Name 'aether-shell','aether-lens' -ErrorAction SilentlyContinue)
        if ($alive.Count -eq 0) { break }
        Start-Sleep -Milliseconds 150
    }
    foreach ($procName in @('aether-shell', 'aether-lens')) {
        foreach ($p in @(Get-Process -Name $procName -ErrorAction SilentlyContinue)) {
            Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
        }
    }
    Start-Sleep -Milliseconds 250
    [int[]]@(Get-Process -Name 'aether-shell','aether-lens' -ErrorAction SilentlyContinue | ForEach-Object { [int]$_.Id })
}

if ($UninstallElevated) {
    if (-not (Test-IsAdmin)) {
        throw '-UninstallElevated needs an elevated PowerShell (Run as administrator).'
    }
    $task = Stop-ElevatedTask
    if ($task) {
        Unregister-ScheduledTask -TaskPath $taskPath -TaskName $taskName -Confirm:$false
    }
    if (Test-Path -LiteralPath $elevExe) {
        Remove-Item -LiteralPath $elevExe -Force
    }
    if ((Test-Path -LiteralPath $elevDir) -and -not (Get-ChildItem -LiteralPath $elevDir -Force | Select-Object -First 1)) {
        Remove-Item -LiteralPath $elevDir -Force
    }
    Remove-UserHelperCopies
    Write-Host "Removed $taskPath$taskName and $elevExe" -ForegroundColor Yellow
    return
}

New-Item -ItemType Directory -Path $installDir -Force | Out-Null
New-Item -ItemType Directory -Path $prevDir -Force | Out-Null

$remainingPids = @()
if ($Rollback) {
    $prevShell = Join-Path $prevDir 'aether-shell.exe'
    if (-not (Test-Path -LiteralPath $prevShell)) {
        throw "No rollback binary found at $prevShell"
    }
    $remainingPids = @([int[]]@(Stop-AllRoles))
    if ($remainingPids.Count -gt 0) {
        $msg = "Process PID(s) [$($remainingPids -join ', ')] could not be stopped (likely running elevated / High IL). Exit AetherShell via tray -> 'Exit AetherShell' first."
        if ($NoLaunch) { Write-Warning $msg } else { throw $msg }
    }
    foreach ($name in $backupNames) {
        $src = Join-Path $prevDir $name
        $dst = Join-Path $installDir $name
        if (Test-Path -LiteralPath $src) {
            Copy-Item -LiteralPath $src -Destination $dst -Force
        } elseif (Test-Path -LiteralPath $dst) {
            Remove-Item -LiteralPath $dst -Force
        }
    }
    Remove-UserHelperCopies
    Write-Host "Rolled back AetherShell binaries from $prevDir" -ForegroundColor Yellow
} else {
    $shellSrc = Join-Path $SourceDir 'aether-shell.exe'
    if (-not (Test-Path -LiteralPath $shellSrc)) {
        throw "Source binary not found: $shellSrc"
    }

    # Staleness safeguard: a source checkout's target\release binary older than the sources.
    $fromRelease = $SourceDir.TrimEnd('\') -ieq ([System.IO.Path]::GetFullPath($releaseDir)).TrimEnd('\')
    if (-not $Build -and $fromRelease -and (Test-Path -LiteralPath $repoManifest)) {
        $binTime = (Get-Item -LiteralPath $shellSrc).LastWriteTimeUtc
        $newer = Get-ChildItem -LiteralPath (Join-Path $repoRoot 'crates') -Recurse -Filter '*.rs' -File -ErrorAction SilentlyContinue |
            Where-Object { $_.LastWriteTimeUtc -gt $binTime } | Select-Object -First 1
        if ($newer) {
            Write-Warning ("$shellSrc (built $($binTime.ToLocalTime().ToString('yyyy-MM-dd HH:mm:ss'))) is older than source files " +
                "(e.g. $($newer.FullName)). It may not contain your latest changes; re-run with -Build to rebuild before installing.")
        }
    }
    $remainingPids = @([int[]]@(Stop-AllRoles))
    if ($remainingPids.Count -gt 0) {
        $msg = "Process PID(s) [$($remainingPids -join ', ')] could not be stopped from Medium IL (likely elevated High IL) and hold Global\AetherShellSingleInstance. Exit AetherShell via tray -> 'Exit AetherShell' before launching AetherShell."
        if ($NoLaunch) { Write-Warning $msg } else { throw $msg }
    }

    # Archive previous installed set before replacing
    foreach ($name in $backupNames) {
        $cur = Join-Path $installDir $name
        $bak = Join-Path $prevDir $name
        if (Test-Path -LiteralPath $cur) {
            Copy-Item -LiteralPath $cur -Destination $bak -Force
        } elseif (Test-Path -LiteralPath $bak) {
            Remove-Item -LiteralPath $bak -Force
        }
    }

    Copy-Item -LiteralPath $shellSrc -Destination $installedShell -Force
    Copy-Item -LiteralPath (Join-Path $repoRoot 'assets\Snow.ico') -Destination $installDir -Force

    # Retire the old standalone aether-lens.exe (archived in .prev); Lens runs inside aether-shell.exe
    $retiredLens = Join-Path $installDir 'aether-lens.exe'
    if (Test-Path -LiteralPath $retiredLens) {
        Remove-Item -LiteralPath $retiredLens -Force
    }

    # The elevated helper never lives in a user-writable folder.
    Remove-UserHelperCopies
    if ($IncludeElevated -or $RegisterElevatedTask) {
        Install-ElevatedHelper (Join-Path $SourceDir 'aether-elevated.exe') ([bool]$RegisterElevatedTask)
    }

    $installedItem = Get-Item -LiteralPath $installedShell
    Write-Host ("Installed AetherShell from $SourceDir to $installDir " +
        "(aether-shell.exe $($installedItem.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss')), $($installedItem.Length) bytes)") -ForegroundColor Green
}

Copy-InstallScripts
try {
    Install-StartMenuShortcuts
} catch {
    Write-Warning "Could not create Start Menu shortcuts: $($_.Exception.Message)"
}

if ($NoAutostart) {
    Write-Host 'Autostart not configured (-NoAutostart).' -ForegroundColor Yellow
} else {
    if (-not (Test-Path -LiteralPath $runKeyPath)) {
        New-Item -Path $runKeyPath -Force | Out-Null
    }
    Set-ItemProperty -LiteralPath $runKeyPath -Name 'AetherShell' -Value "`"$installedShell`""
    Write-Host 'Autostart enabled (HKCU Run\AetherShell).' -ForegroundColor Green
}
Write-Host "Uninstall: powershell -ExecutionPolicy Bypass -File `"$(Join-Path $installDir 'scripts\Uninstall-AetherShell.ps1')`""

if (-not $NoLaunch) {
    Start-Process -FilePath $installedShell
}
