<#
.SYNOPSIS
    Reverts changes made by Debloat-Windows11.ps1.

.DESCRIPTION
    Default: uses the newest (or given) backup folder's manifest.json to restore every
    value exactly (re-set previous value, or delete values that did not exist before).
    -UseRegFiles: imports the exported .reg files instead (does not delete added values).
    -Defaults: ignores backups and removes the policy values / resets Windows defaults.

.EXAMPLE
    .\Restore-Windows11.ps1 -WhatIf
    .\Restore-Windows11.ps1 -BackupDir "$env:APPDATA\AetherShell\backups\20261129-120000"
    .\Restore-Windows11.ps1 -Defaults
#>
[CmdletBinding(SupportsShouldProcess = $true, DefaultParameterSetName = 'Manifest')]
param(
    [Parameter(ParameterSetName = 'Manifest')]
    [Parameter(ParameterSetName = 'RegFiles')]
    [string]$BackupDir,
    [Parameter(ParameterSetName = 'RegFiles', Mandatory = $true)]
    [switch]$UseRegFiles,
    [Parameter(ParameterSetName = 'Defaults', Mandatory = $true)]
    [switch]$Defaults
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin -and -not $WhatIfPreference) {
    Write-Error 'Run as Administrator (HKLM policies are restored), or use -WhatIf.'
    exit 1
}

function Write-Log([string]$Message, [string]$Level = 'INFO') {
    $line = '{0} [{1}] {2}' -f (Get-Date -Format 'HH:mm:ss'), $Level, $Message
    if ($Level -eq 'WARN') { Write-Warning $Message } else { Write-Host $line }
}

if ($Defaults) {
    # Policy values are deleted (=> Windows default); user values reset to stock defaults.
    $remove = @(
        @('HKLM:\SOFTWARE\Policies\Microsoft\Windows\DataCollection', 'AllowTelemetry'),
        @('HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\DataCollection', 'AllowTelemetry'),
        @('HKCU:\Software\Policies\Microsoft\Windows\WindowsCopilot', 'TurnOffWindowsCopilot'),
        @('HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsCopilot', 'TurnOffWindowsCopilot'),
        @('HKLM:\SOFTWARE\Policies\Microsoft\Dsh', 'AllowNewsAndInterests'),
        @('HKCU:\Software\Policies\Microsoft\Windows\Explorer', 'DisableSearchBoxSuggestions'),
        @('HKLM:\SOFTWARE\Policies\Microsoft\Windows\Windows Search', 'DisableWebSearch'),
        @('HKLM:\SOFTWARE\Policies\Microsoft\Windows\Windows Search', 'ConnectedSearchUseWeb'),
        @('HKLM:\SOFTWARE\Policies\Microsoft\Windows\CloudContent', 'DisableWindowsConsumerFeatures'),
        @('HKLM:\SOFTWARE\Policies\Microsoft\Windows\CloudContent', 'DisableSoftLanding'),
        @('HKLM:\SOFTWARE\Policies\Microsoft\Windows\GameDVR', 'AllowGameDVR')
    )
    foreach ($r in $remove) {
        $p = $r[0]; $n = $r[1]
        if ((Test-Path -LiteralPath $p) -and ((Get-Item -LiteralPath $p).GetValueNames() -contains $n)) {
            if ($PSCmdlet.ShouldProcess("$p\$n", 'Remove policy value')) {
                Remove-ItemProperty -LiteralPath $p -Name $n; Write-Log "Removed $p\$n"
            }
        }
    }
    $set = @(
        @('HKCU:\Control Panel\Mouse', 'MouseSpeed', '1', 'String'),
        @('HKCU:\Control Panel\Mouse', 'MouseThreshold1', '6', 'String'),
        @('HKCU:\Control Panel\Mouse', 'MouseThreshold2', '10', 'String'),
        @('HKCU:\System\GameConfigStore', 'GameDVR_Enabled', 1, 'DWord'),
        @('HKCU:\Software\Microsoft\Windows\CurrentVersion\GameDVR', 'AppCaptureEnabled', 1, 'DWord'),
        @('HKCU:\Software\Microsoft\Windows\CurrentVersion\Search', 'BingSearchEnabled', 1, 'DWord'),
        @('HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced', 'ShowCopilotButton', 1, 'DWord'),
        @('HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced', 'Start_IrisRecommendations', 1, 'DWord'),
        @('HKCU:\Software\Microsoft\Windows\CurrentVersion\AdvertisingInfo', 'Enabled', 1, 'DWord')
    )
    foreach ($s in $set) {
        if ($PSCmdlet.ShouldProcess("$($s[0])\$($s[1]) = $($s[2])", 'Set default')) {
            if (-not (Test-Path -LiteralPath $s[0])) { New-Item -Path $s[0] -Force | Out-Null }
            New-ItemProperty -LiteralPath $s[0] -Name $s[1] -Value $s[2] -PropertyType $s[3] -Force | Out-Null
            Write-Log "Set $($s[0])\$($s[1]) = $($s[2])"
        }
    }
    $cdm = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager'
    if (Test-Path -LiteralPath $cdm) {
        foreach ($n in 'SubscribedContent-338388Enabled', 'SubscribedContent-338389Enabled', 'SubscribedContent-338393Enabled',
            'SubscribedContent-353694Enabled', 'SubscribedContent-353696Enabled', 'SubscribedContent-310093Enabled',
            'SystemPaneSuggestionsEnabled', 'SoftLandingEnabled', 'RotatingLockScreenOverlayEnabled',
            'SilentInstalledAppsEnabled', 'PreInstalledAppsEnabled', 'OemPreInstalledAppsEnabled') {
            if ((Get-Item -LiteralPath $cdm).GetValueNames() -contains $n -and $PSCmdlet.ShouldProcess("$cdm\$n", 'Remove (default)')) {
                Remove-ItemProperty -LiteralPath $cdm -Name $n; Write-Log "Removed $cdm\$n"
            }
        }
    }
    Write-Log 'Defaults restored. Sign out for all changes to apply.'
    return
}

$root = Join-Path $env:APPDATA 'AetherShell\backups'
if (-not $BackupDir) {
    $latest = Get-ChildItem -LiteralPath $root -Directory -ErrorAction SilentlyContinue | Sort-Object Name -Descending | Select-Object -First 1
    if (-not $latest) { Write-Error "No backups found in $root. Use -Defaults instead."; exit 1 }
    $BackupDir = $latest.FullName
}
if (-not (Test-Path -LiteralPath $BackupDir)) { Write-Error "Backup dir not found: $BackupDir"; exit 1 }
Write-Log "Restoring from $BackupDir"

if ($UseRegFiles) {
    foreach ($f in @(Get-ChildItem -LiteralPath $BackupDir -Filter '*.reg' | Sort-Object Name)) {
        if ($PSCmdlet.ShouldProcess($f.FullName, 'reg import')) {
            & reg.exe import $f.FullName 2>&1 | Out-Null
            if ($LASTEXITCODE -eq 0) { Write-Log "Imported $($f.Name)" } else { Write-Log "Import failed: $($f.Name)" 'WARN' }
        }
    }
    Write-Log 'Note: .reg import restores previous values but does not delete values the debloat created. Use manifest mode for an exact revert.'
    return
}

$manifestPath = Join-Path $BackupDir 'manifest.json'
if (-not (Test-Path -LiteralPath $manifestPath)) { Write-Error "manifest.json missing in $BackupDir (try -UseRegFiles)."; exit 1 }
$entries = @(Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json)
foreach ($e in $entries) {
    $target = "$($e.Path)\$($e.Name)"
    try {
        if ($e.ValueExisted) {
            if ($PSCmdlet.ShouldProcess("$target = $($e.PreviousValue)", 'Restore previous value')) {
                if (-not (Test-Path -LiteralPath $e.Path)) { New-Item -Path $e.Path -Force | Out-Null }
                $val = $e.PreviousValue
                if ($e.PreviousKind -eq 'MultiString') { $val = [string[]]@($val) }
                if ($e.PreviousKind -eq 'Binary') { $val = [byte[]]@($val) }
                New-ItemProperty -LiteralPath $e.Path -Name $e.Name -Value $val -PropertyType $e.PreviousKind -Force | Out-Null
                Write-Log "Restored $target"
            }
        } elseif ((Test-Path -LiteralPath $e.Path) -and ((Get-Item -LiteralPath $e.Path).GetValueNames() -contains $e.Name)) {
            if ($PSCmdlet.ShouldProcess($target, 'Remove value added by debloat')) {
                Remove-ItemProperty -LiteralPath $e.Path -Name $e.Name
                Write-Log "Removed $target"
            }
        }
    } catch {
        Write-Log "Failed $target : $($_.Exception.Message)" 'WARN'
    }
}
$runBackup = Join-Path $BackupDir 'Run_before_oldbars.reg'
if ((Test-Path -LiteralPath $runBackup) -and $PSCmdlet.ShouldProcess($runBackup, 'reg import (startup entries)')) {
    & reg.exe import $runBackup 2>&1 | Out-Null; Write-Log 'Restored HKCU Run entries'
}
foreach ($lnk in @(Get-ChildItem -LiteralPath $BackupDir -Filter '*.lnk' -ErrorAction SilentlyContinue)) {
    $dest = [Environment]::GetFolderPath('Startup')
    if ($PSCmdlet.ShouldProcess($lnk.FullName, "Copy back to $dest")) {
        Copy-Item -LiteralPath $lnk.FullName -Destination $dest; Write-Log "Restored startup shortcut $($lnk.Name)"
    }
}
Write-Log 'Restore complete. Sign out for all changes to apply.'
