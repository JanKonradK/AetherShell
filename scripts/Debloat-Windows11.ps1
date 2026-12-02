<#
.SYNOPSIS
    AetherShell Windows 11 debloat: privacy, ads, Copilot/Widgets, mouse accel, Game DVR.

.DESCRIPTION
    Every registry key touched is exported to %APPDATA%\AetherShell\backups\<timestamp>\
    (one .reg file per key) BEFORE modification, plus manifest.json with each value's
    previous state, so Restore-Windows11.ps1 can revert exactly.

    Strictly preserved (never touched): Windows Defender, Windows Update, Game Mode
    (GameBar\AutoGameModeEnabled), Xbox Live auth / Gaming Services (XblAuthManager,
    XboxNetApiSvc, GamingServices) and the Xbox / Gaming App packages.

.PARAMETER RemoveBloatAppx
    Also removes a conservative list of consumer Appx packages for the current user.

.PARAMETER DisableOldBars
    Stops Rainmeter / Raycast and removes their startup entries (HKCU Run + Startup folder).

.EXAMPLE
    .\Debloat-Windows11.ps1 -WhatIf
    .\Debloat-Windows11.ps1 -RemoveBloatAppx -DisableOldBars
#>
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [switch]$RemoveBloatAppx,
    [switch]$DisableOldBars
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin -and -not $WhatIfPreference) {
    Write-Error 'This script modifies HKLM policies and must be run as Administrator (or use -WhatIf).'
    exit 1
}

$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$backupDir = Join-Path $env:APPDATA "AetherShell\backups\$stamp"
$logFile = Join-Path $backupDir 'debloat.log'
if (-not $WhatIfPreference) {
    New-Item -ItemType Directory -Force -Path $backupDir | Out-Null
}

function Write-Log {
    param([string]$Message, [string]$Level = 'INFO')
    $line = '{0} [{1}] {2}' -f (Get-Date -Format 'HH:mm:ss'), $Level, $Message
    switch ($Level) {
        'WARN' { Write-Warning $Message }
        'ERROR' { Write-Host $line -ForegroundColor Red }
        default { Write-Host $line }
    }
    if (-not $WhatIfPreference) { Add-Content -LiteralPath $logFile -Value $line }
}

# ---- Tweak table ------------------------------------------------------------
# Path uses PowerShell provider form; Type is a RegistryValueKind name.
$tweaks = @(
    # Telemetry
    @{ Path = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\DataCollection'; Name = 'AllowTelemetry'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\DataCollection'; Name = 'AllowTelemetry'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\AdvertisingInfo'; Name = 'Enabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Privacy'; Name = 'TailoredExperiencesWithDiagnosticDataEnabled'; Value = 0; Type = 'DWord' }
    # Copilot
    @{ Path = 'HKCU:\Software\Policies\Microsoft\Windows\WindowsCopilot'; Name = 'TurnOffWindowsCopilot'; Value = 1; Type = 'DWord' }
    @{ Path = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsCopilot'; Name = 'TurnOffWindowsCopilot'; Value = 1; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced'; Name = 'ShowCopilotButton'; Value = 0; Type = 'DWord' }
    # Widgets
    @{ Path = 'HKLM:\SOFTWARE\Policies\Microsoft\Dsh'; Name = 'AllowNewsAndInterests'; Value = 0; Type = 'DWord' }
    # Bing / web search in Start
    @{ Path = 'HKCU:\Software\Policies\Microsoft\Windows\Explorer'; Name = 'DisableSearchBoxSuggestions'; Value = 1; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Search'; Name = 'BingSearchEnabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Windows Search'; Name = 'DisableWebSearch'; Value = 1; Type = 'DWord' }
    @{ Path = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Windows Search'; Name = 'ConnectedSearchUseWeb'; Value = 0; Type = 'DWord' }
    # Start / Settings / Lock screen ads & tips (ContentDeliveryManager)
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager'; Name = 'SubscribedContent-338388Enabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager'; Name = 'SubscribedContent-338389Enabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager'; Name = 'SubscribedContent-338393Enabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager'; Name = 'SubscribedContent-353694Enabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager'; Name = 'SubscribedContent-353696Enabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager'; Name = 'SubscribedContent-310093Enabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager'; Name = 'SystemPaneSuggestionsEnabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager'; Name = 'SoftLandingEnabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager'; Name = 'RotatingLockScreenOverlayEnabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager'; Name = 'SilentInstalledAppsEnabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager'; Name = 'PreInstalledAppsEnabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager'; Name = 'OemPreInstalledAppsEnabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced'; Name = 'Start_IrisRecommendations'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\UserProfileEngagement'; Name = 'ScoobeSystemSettingEnabled'; Value = 0; Type = 'DWord' }
    # Consumer features
    @{ Path = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\CloudContent'; Name = 'DisableWindowsConsumerFeatures'; Value = 1; Type = 'DWord' }
    @{ Path = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\CloudContent'; Name = 'DisableSoftLanding'; Value = 1; Type = 'DWord' }
    # Mouse acceleration off ("Enhance pointer precision")
    @{ Path = 'HKCU:\Control Panel\Mouse'; Name = 'MouseSpeed'; Value = '0'; Type = 'String' }
    @{ Path = 'HKCU:\Control Panel\Mouse'; Name = 'MouseThreshold1'; Value = '0'; Type = 'String' }
    @{ Path = 'HKCU:\Control Panel\Mouse'; Name = 'MouseThreshold2'; Value = '0'; Type = 'String' }
    # Game DVR / background capture (Game Mode itself is NOT touched)
    @{ Path = 'HKCU:\System\GameConfigStore'; Name = 'GameDVR_Enabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\GameDVR'; Name = 'AppCaptureEnabled'; Value = 0; Type = 'DWord' }
    @{ Path = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\GameDVR'; Name = 'AllowGameDVR'; Value = 0; Type = 'DWord' }
)

# Safety net: refuse anything that would touch protected areas.
$protectedPattern = 'Windows Defender|WindowsUpdate|\\GameBar|Xbl|XboxNetApi|GamingServices'
foreach ($t in $tweaks) {
    if ("$($t.Path)\$($t.Name)" -match $protectedPattern) {
        throw "Tweak table touches a protected area: $($t.Path)\$($t.Name)"
    }
}

function ConvertTo-RegExePath([string]$psPath) {
    $psPath -replace '^HKLM:\\', 'HKEY_LOCAL_MACHINE\' -replace '^HKCU:\\', 'HKEY_CURRENT_USER\'
}

# ---- 1. Backup -----------------------------------------------------------------
Write-Log "AetherShell debloat starting (WhatIf=$([bool]$WhatIfPreference)). Backup dir: $backupDir"
$manifest = New-Object System.Collections.Generic.List[object]
$exported = @{}
foreach ($t in $tweaks) {
    $prev = $null; $prevKind = $null; $keyExisted = Test-Path -LiteralPath $t.Path
    if ($keyExisted) {
        $item = Get-Item -LiteralPath $t.Path
        if ($item.GetValueNames() -contains $t.Name) {
            $prev = $item.GetValue($t.Name, $null, 'DoNotExpandEnvironmentNames')
            $prevKind = $item.GetValueKind($t.Name).ToString()
        }
    }
    $manifest.Add([pscustomobject]@{
            Path = $t.Path; Name = $t.Name; KeyExisted = $keyExisted
            ValueExisted = ($null -ne $prevKind); PreviousValue = $prev; PreviousKind = $prevKind
            NewValue = $t.Value; NewKind = $t.Type
        })
    if ($keyExisted -and -not $exported.ContainsKey($t.Path)) {
        $exported[$t.Path] = $true
        $file = Join-Path $backupDir (('{0:D2}_' -f $exported.Count) + (($t.Path -replace '[\\:\s]', '_')) + '.reg')
        if ($WhatIfPreference) {
            Write-Log "WhatIf: would export $($t.Path) -> $file"
        } else {
            & reg.exe export (ConvertTo-RegExePath $t.Path) $file /y | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "Backup export failed for $($t.Path); aborting before any change." }
            Write-Log "Exported $($t.Path)"
        }
    }
}
if (-not $WhatIfPreference) {
    $manifest | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $backupDir 'manifest.json') -Encoding UTF8
    Write-Log "Wrote manifest.json ($($manifest.Count) values)"
}

# ---- 2. Apply registry tweaks ---------------------------------------------------
$applied = 0
foreach ($t in $tweaks) {
    $target = "$($t.Path)\$($t.Name) = $($t.Value)"
    if ($PSCmdlet.ShouldProcess($target, 'Set registry value')) {
        try {
            if (-not (Test-Path -LiteralPath $t.Path)) { New-Item -Path $t.Path -Force | Out-Null }
            New-ItemProperty -LiteralPath $t.Path -Name $t.Name -Value $t.Value -PropertyType $t.Type -Force | Out-Null
            $applied++
            Write-Log "Set $target"
        } catch {
            Write-Log "Failed $target : $($_.Exception.Message)" 'ERROR'
        }
    }
}

# ---- 3. Optional: Appx bloat ----------------------------------------------------
if ($RemoveBloatAppx) {
    # Conservative list. Xbox / GamingApp / Store / Defender UI deliberately excluded.
    $bloat = @(
        'Microsoft.BingNews', 'Microsoft.BingWeather', 'Microsoft.BingSearch', 'Microsoft.GetHelp',
        'Microsoft.Getstarted', 'Microsoft.MicrosoftSolitaireCollection', 'Microsoft.MicrosoftOfficeHub',
        'Microsoft.People', 'Microsoft.PowerAutomateDesktop', 'Microsoft.Todos', 'Microsoft.WindowsFeedbackHub',
        'Microsoft.WindowsMaps', 'Microsoft.ZuneMusic', 'Microsoft.ZuneVideo', 'Clipchamp.Clipchamp',
        'MicrosoftCorporationII.QuickAssist', 'Microsoft.549981C3F5F10', 'MicrosoftTeams', 'Microsoft.Copilot'
    )
    foreach ($name in $bloat) {
        $pkgs = @(Get-AppxPackage -Name $name -ErrorAction SilentlyContinue)
        foreach ($p in $pkgs) {
            if ($PSCmdlet.ShouldProcess($p.PackageFullName, 'Remove-AppxPackage')) {
                try { Remove-AppxPackage -Package $p.PackageFullName; Write-Log "Removed Appx $($p.Name)" }
                catch { Write-Log "Could not remove $($p.Name): $($_.Exception.Message)" 'WARN' }
            }
        }
    }
}

# ---- 4. Optional: old bars (Rainmeter / Raycast) --------------------------------
if ($DisableOldBars) {
    foreach ($procName in 'Rainmeter', 'Raycast') {
        foreach ($p in @(Get-Process -Name $procName -ErrorAction SilentlyContinue)) {
            if ($PSCmdlet.ShouldProcess("$procName (pid $($p.Id))", 'Stop-Process')) {
                Stop-Process -Id $p.Id -Force; Write-Log "Stopped $procName"
            }
        }
    }
    $runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    if (Test-Path -LiteralPath $runKey) {
        $runItem = Get-Item -LiteralPath $runKey
        $hits = @($runItem.GetValueNames() | Where-Object { $_ -match 'Rainmeter|Raycast' -or "$($runItem.GetValue($_))" -match 'Rainmeter|Raycast' })
        if ($hits.Count -gt 0 -and -not $WhatIfPreference) {
            & reg.exe export 'HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run' (Join-Path $backupDir 'Run_before_oldbars.reg') /y | Out-Null
        }
        foreach ($h in $hits) {
            if ($PSCmdlet.ShouldProcess("$runKey\$h", 'Remove startup entry')) {
                Remove-ItemProperty -LiteralPath $runKey -Name $h; Write-Log "Removed Run entry $h"
            }
        }
    }
    $startup = [Environment]::GetFolderPath('Startup')
    foreach ($lnk in @(Get-ChildItem -LiteralPath $startup -Filter '*.lnk' -ErrorAction SilentlyContinue | Where-Object { $_.Name -match 'Rainmeter|Raycast' })) {
        if ($PSCmdlet.ShouldProcess($lnk.FullName, 'Move startup shortcut to backup')) {
            Move-Item -LiteralPath $lnk.FullName -Destination $backupDir; Write-Log "Moved startup shortcut $($lnk.Name) to backup"
        }
    }
}

Write-Log "Done. $applied registry values set. Sign out (or restart Explorer) for all changes to apply."
if (-not $WhatIfPreference) { Write-Log "Revert with: .\Restore-Windows11.ps1 -BackupDir `"$backupDir`"" }
