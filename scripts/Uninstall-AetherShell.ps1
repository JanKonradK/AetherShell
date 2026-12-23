<#
.SYNOPSIS
    Uninstalls AetherShell for the current user and restores the Windows taskbar.

.DESCRIPTION
    1. Runs `aether-shell.exe --restore-taskbar` so any taskbar / desktop change is undone.
    2. Stops `aether-shell.exe` (and the retired `aether-lens.exe`).
    3. Removes the `HKCU\...\Run\AetherShell` autostart entry and the Start Menu shortcuts.
    4. Removes the per-user default-app candidates of Aether Photos / Video: the
       `HKCU\Software\Classes\AetherShell.*` ProgIDs (AetherShell.Photo, AetherShell.Video), the
       `HKCU\Software\AetherShell\Capabilities` key (then `HKCU\Software\AetherShell` when empty) and
       the `AetherShell` value under `HKCU\Software\RegisteredApplications`. Windows' own
       `UserChoice` keys are never touched.
    5. Deletes `%LOCALAPPDATA%\Programs\AetherShell` (including `.prev` and `scripts`) and
       `%LOCALAPPDATA%\AetherShell` (caches, taskbar journal).

    Your settings in `%APPDATA%\AetherShell` (config, notes, debloat registry backups) are KEPT unless
    you pass `-PurgeConfig`.

.PARAMETER RemoveElevated
    Also removes the optional elevated RTSS helper: the `\AetherShell\ElevatedHelper` scheduled task
    and `%ProgramFiles%\AetherShell`. Needs an elevated PowerShell.

.PARAMETER PurgeConfig
    Also deletes `%APPDATA%\AetherShell` (config.v3.toml, legacy config.toml, notes, and the
    Debloat-Windows11.ps1 registry backups that Restore-Windows11.ps1 needs).

.EXAMPLE
    .\Uninstall-AetherShell.ps1 -WhatIf
    .\Uninstall-AetherShell.ps1
    .\Uninstall-AetherShell.ps1 -RemoveElevated -PurgeConfig    # elevated PowerShell
#>
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [switch]$RemoveElevated,
    [switch]$PurgeConfig
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$installDir  = Join-Path $env:LOCALAPPDATA 'Programs\AetherShell'
$installedShell = Join-Path $installDir 'aether-shell.exe'
$localData   = Join-Path $env:LOCALAPPDATA 'AetherShell'
$roamingData = Join-Path $env:APPDATA 'AetherShell'
$runKeyPath  = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$classesPath = 'HKCU:\Software\Classes'
$appKeyPath  = 'HKCU:\Software\AetherShell'
$capsPath    = Join-Path $appKeyPath 'Capabilities'
$regAppsPath = 'HKCU:\Software\RegisteredApplications'
$programs    = [Environment]::GetFolderPath('Programs')
$shortcuts   = @(
    (Join-Path $programs 'Snow.lnk'),
    (Join-Path $programs ('Snow {0} Restore Windows.lnk' -f [char]0x2014)),
    (Join-Path $programs 'AetherShell.lnk'),
    (Join-Path $programs ('AetherShell {0} Restore Windows.lnk' -f [char]0x2014))
)
$elevDir   = Join-Path $env:ProgramFiles 'AetherShell'
$taskPath  = '\AetherShell\'
$taskName  = 'ElevatedHelper'

function Test-IsAdmin {
    $id = [System.Security.Principal.WindowsIdentity]::GetCurrent()
    (New-Object System.Security.Principal.WindowsPrincipal($id)).IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Remove-PathIfPresent([string]$Path, [string]$Label) {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    if ($PSCmdlet.ShouldProcess($Path, "Remove $Label")) {
        try {
            Remove-Item -LiteralPath $Path -Recurse -Force
            Write-Host "Removed $Label ($Path)" -ForegroundColor Yellow
        } catch {
            Write-Warning "Could not remove $Path : $($_.Exception.Message)"
        }
    }
}

if ($RemoveElevated -and -not (Test-IsAdmin) -and -not $WhatIfPreference) {
    throw '-RemoveElevated needs an elevated PowerShell (Run as administrator).'
}

# Never hold a handle on a folder we are about to delete (this script may live inside it).
Set-Location -LiteralPath $env:TEMP

# ---- 1. Restore the Windows taskbar first --------------------------------------
if (Test-Path -LiteralPath $installedShell) {
    if ($PSCmdlet.ShouldProcess($installedShell, 'Run --restore-taskbar')) {
        try {
            $p = Start-Process -FilePath $installedShell -ArgumentList '--restore-taskbar' -PassThru -WindowStyle Hidden
            if (-not $p.WaitForExit(15000)) {
                Write-Warning '--restore-taskbar did not finish within 15 s; continuing.'
            } else {
                Write-Host 'Windows taskbar restored.' -ForegroundColor Green
            }
        } catch {
            Write-Warning "Could not run --restore-taskbar: $($_.Exception.Message)"
        }
    }
} else {
    Write-Host "No installed binary at $installedShell; skipping taskbar restore."
}

# ---- 2. Stop running instances -------------------------------------------------
$names = @('aether-shell', 'aether-lens')
foreach ($p in @(Get-Process -Name $names -ErrorAction SilentlyContinue)) {
    if ($PSCmdlet.ShouldProcess("$($p.ProcessName) (pid $($p.Id))", 'Close')) {
        try { if ($p.MainWindowHandle -ne 0) { $null = $p.CloseMainWindow() } } catch {}
    }
}
if (-not $WhatIfPreference) {
    $deadline = (Get-Date).AddSeconds(5)
    while ((Get-Date) -lt $deadline -and @(Get-Process -Name $names -ErrorAction SilentlyContinue).Count -gt 0) {
        Start-Sleep -Milliseconds 150
    }
    foreach ($p in @(Get-Process -Name $names -ErrorAction SilentlyContinue)) {
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    }
    Start-Sleep -Milliseconds 250
    $left = @(Get-Process -Name $names -ErrorAction SilentlyContinue)
    if ($left.Count -gt 0) {
        Write-Warning "PID(s) $($left.Id -join ', ') still running (elevated?). Exit AetherShell from the tray, then re-run."
    }
}

# ---- 3. Optional elevated helper -----------------------------------------------
$task = Get-ScheduledTask -TaskPath $taskPath -TaskName $taskName -ErrorAction SilentlyContinue
if ($RemoveElevated) {
    if ($task -and $PSCmdlet.ShouldProcess("$taskPath$taskName", 'Unregister scheduled task')) {
        Stop-ScheduledTask -TaskPath $taskPath -TaskName $taskName -ErrorAction SilentlyContinue
        Unregister-ScheduledTask -TaskPath $taskPath -TaskName $taskName -Confirm:$false
        Write-Host "Removed scheduled task $taskPath$taskName" -ForegroundColor Yellow
    }
    foreach ($p in @(Get-Process -Name 'aether-elevated' -ErrorAction SilentlyContinue)) {
        if ($PSCmdlet.ShouldProcess("aether-elevated (pid $($p.Id))", 'Stop-Process')) {
            Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
        }
    }
    if (-not $WhatIfPreference) { Start-Sleep -Milliseconds 250 }
    Remove-PathIfPresent $elevDir 'elevated helper'
} elseif ($task -or (Test-Path -LiteralPath $elevDir)) {
    Write-Warning "The elevated RTSS helper is still installed ($elevDir). Re-run with -RemoveElevated from an elevated PowerShell to remove it."
}

# ---- 4. Autostart and shortcuts -----------------------------------------------
if (Test-Path -LiteralPath $runKeyPath) {
    $run = Get-Item -LiteralPath $runKeyPath
    if (($run.GetValueNames() -contains 'AetherShell') -and $PSCmdlet.ShouldProcess("$runKeyPath\AetherShell", 'Remove autostart entry')) {
        Remove-ItemProperty -LiteralPath $runKeyPath -Name 'AetherShell'
        Write-Host 'Removed autostart entry.' -ForegroundColor Yellow
    }
}
foreach ($lnk in $shortcuts) {
    Remove-PathIfPresent $lnk 'Start Menu shortcut'
}

# ---- 4b. Default-app candidates (HKCU only) -----------------------------------
# Only AetherShell's own keys: ProgIDs named `AetherShell.<Role>`, its Capabilities, and its
# RegisteredApplications value. Nothing else under Software\Classes is enumerated for removal.
$progIds = @('AetherShell.Photo', 'AetherShell.Video')
if (Test-Path -LiteralPath $classesPath) {
    $progIds += @(Get-ChildItem -LiteralPath $classesPath -ErrorAction SilentlyContinue |
        Where-Object { $_.PSChildName -like 'AetherShell.*' } |
        ForEach-Object { $_.PSChildName })
}
foreach ($id in @($progIds | Sort-Object -Unique)) {
    if ($id -notmatch '^AetherShell\.[A-Za-z0-9]+$') { continue }
    $key = Join-Path $classesPath $id
    if ((Test-Path -LiteralPath $key) -and $PSCmdlet.ShouldProcess("HKCU\Software\Classes\$id", 'Remove ProgID')) {
        try {
            Remove-Item -LiteralPath $key -Recurse -Force
            Write-Host "Removed ProgID $id" -ForegroundColor Yellow
        } catch {
            Write-Warning "Could not remove ProgID $id : $($_.Exception.Message)"
        }
    }
}
if ((Test-Path -LiteralPath $capsPath) -and $PSCmdlet.ShouldProcess('HKCU\Software\AetherShell\Capabilities', 'Remove default-app capabilities')) {
    try {
        Remove-Item -LiteralPath $capsPath -Recurse -Force
        Write-Host 'Removed default-app capabilities.' -ForegroundColor Yellow
    } catch {
        Write-Warning "Could not remove $capsPath : $($_.Exception.Message)"
    }
}
if (Test-Path -LiteralPath $appKeyPath) {
    $appKey = Get-Item -LiteralPath $appKeyPath
    # Under -WhatIf, Capabilities is still there but would be gone by now.
    $subKeys = @($appKey.GetSubKeyNames() | Where-Object { -not ($WhatIfPreference -and $_ -eq 'Capabilities') })
    $empty = ($subKeys.Count -eq 0) -and ($appKey.ValueCount -eq 0)
    if ($empty -and $PSCmdlet.ShouldProcess('HKCU\Software\AetherShell', 'Remove empty key')) {
        Remove-Item -LiteralPath $appKeyPath -Force -ErrorAction SilentlyContinue
    } elseif (-not $empty -and -not $WhatIfPreference) {
        Write-Host 'Kept HKCU\Software\AetherShell (it still holds other values).'
    }
}
if (Test-Path -LiteralPath $regAppsPath) {
    $regApps = Get-Item -LiteralPath $regAppsPath
    if (($regApps.GetValueNames() -contains 'AetherShell') -and $PSCmdlet.ShouldProcess('HKCU\Software\RegisteredApplications\AetherShell', 'Remove registered application')) {
        Remove-ItemProperty -LiteralPath $regAppsPath -Name 'AetherShell'
        Write-Host 'Removed the RegisteredApplications entry.' -ForegroundColor Yellow
    }
}

# ---- 5. Program files and caches ----------------------------------------------
Remove-PathIfPresent $installDir 'program folder'
Remove-PathIfPresent $localData 'local cache'

# ---- 6. Optional: user configuration -----------------------------------------
if ($PurgeConfig) {
    Remove-PathIfPresent $roamingData 'configuration'
} elseif (Test-Path -LiteralPath $roamingData) {
    Write-Host "Kept your settings in $roamingData (pass -PurgeConfig to delete them)."
}

Write-Host 'AetherShell uninstalled.' -ForegroundColor Green
