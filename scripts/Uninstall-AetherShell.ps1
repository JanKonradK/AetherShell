<#
.SYNOPSIS
    Uninstalls AetherShell for the current user and restores the Windows taskbar.

.DESCRIPTION
    1. Runs `aether-shell.exe --restore-taskbar` and waits for its result, so any taskbar / desktop
       change is undone.
    2. Stops the installed `aether-shell.exe` (and the retired `aether-lens.exe`) of this session.
       When step 1 failed it runs once more now. When that fails too, nothing is removed: the
       program that can restore Windows and its records stay, and the script ends with an error.
       `-Force` removes them anyway.
    3. Removes the `HKCU\...\Run\AetherShell` autostart entry and the Start Menu shortcuts that
       start this installation.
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

.PARAMETER Force
    Removes AetherShell even if the Windows desktop could not be restored.

.EXAMPLE
    .\Uninstall-AetherShell.ps1 -WhatIf
    .\Uninstall-AetherShell.ps1
    .\Uninstall-AetherShell.ps1 -RemoveElevated -PurgeConfig    # elevated PowerShell
#>
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [switch]$RemoveElevated,
    [switch]$PurgeConfig,
    [switch]$Force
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

$script:leftovers = 0
# ---- Shell processes (this block is the same in Install- and Uninstall-AetherShell.ps1) ----
# Only the installed copy in this session counts. The guard ("--guard") waits for the shell to end
# and then puts the taskbar back: it is never stopped while it may still have to do that.
$script:roleNames = @('aether-shell.exe', 'aether-lens.exe')

function Get-InstalledRole([string]$Dir) {
    $session = [System.Diagnostics.Process]::GetCurrentProcess().SessionId
    $prefix = [System.IO.Path]::GetFullPath($Dir).TrimEnd('\') + '\'
    foreach ($name in $script:roleNames) {
        foreach ($p in @(Get-CimInstance -ClassName Win32_Process -Filter "Name='$name'" -ErrorAction SilentlyContinue)) {
            if ($p.SessionId -ne $session) { continue }
            # An elevated copy does not tell its path; it is reported, not touched.
            $known = [bool]$p.ExecutablePath
            if ($known -and -not $p.ExecutablePath.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) { continue }
            [pscustomobject]@{ Id = [int]$p.ProcessId; Known = $known; Guard = ([string]$p.CommandLine) -match '\s--guard(\s|$)' }
        }
    }
}

function Send-ShellClose([int[]]$Ids) {
    if (-not ('AetherShellSetup.Native' -as [type])) {
        Add-Type -Namespace AetherShellSetup -Name Native -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
public static extern System.IntPtr FindWindowEx(System.IntPtr parent, System.IntPtr after, string cls, System.IntPtr title);
[System.Runtime.InteropServices.DllImport("user32.dll")]
public static extern uint GetWindowThreadProcessId(System.IntPtr hwnd, out uint pid);
[System.Runtime.InteropServices.DllImport("user32.dll")]
public static extern bool PostMessage(System.IntPtr hwnd, uint msg, System.IntPtr wp, System.IntPtr lp);
'@
    }
    $h = [IntPtr]::Zero
    while ($true) {
        $h = [AetherShellSetup.Native]::FindWindowEx([IntPtr]::Zero, $h, 'AetherShellBar', [IntPtr]::Zero)
        if ($h -eq [IntPtr]::Zero) { break }
        $owner = [uint32]0
        $null = [AetherShellSetup.Native]::GetWindowThreadProcessId($h, [ref]$owner)
        if ($Ids -contains [int]$owner) { $null = [AetherShellSetup.Native]::PostMessage($h, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) }
    }
}

function Wait-RoleExit([string]$Dir, [int]$Seconds, [switch]$Guards) {
    $deadline = (Get-Date).AddSeconds($Seconds)
    while ($true) {
        $left = @(Get-InstalledRole $Dir | Where-Object { $_.Known -and ($Guards -or -not $_.Guard) })
        if ($left.Count -eq 0 -or (Get-Date) -ge $deadline) { return $left }
        Start-Sleep -Milliseconds 150
    }
}

# Closes the shell, then lets the guard finish. Returns the ids that still run.
function Stop-InstalledRole([string]$Dir) {
    $shell = @(Get-InstalledRole $Dir | Where-Object { $_.Known -and -not $_.Guard })
    if ($shell.Count -gt 0) {
        Send-ShellClose ([int[]]@($shell | ForEach-Object { $_.Id }))
        foreach ($p in @(Wait-RoleExit $Dir 8)) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
    }
    # The guard tries for up to 30 s while Explorer is away.
    foreach ($p in @(Wait-RoleExit $Dir 35 -Guards)) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
    $null = Wait-RoleExit $Dir 2 -Guards
    @(Get-InstalledRole $Dir | ForEach-Object { $_.Id })
}
# ---- End of the common block ----

function Remove-PathIfPresent([string]$Path, [string]$Label) {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    if ($PSCmdlet.ShouldProcess($Path, "Remove $Label")) {
        try {
            Remove-Item -LiteralPath $Path -Recurse -Force
            Write-Host "Removed $Label ($Path)" -ForegroundColor Yellow
        } catch {
            Write-Warning "Could not remove $Path : $($_.Exception.Message)"
            $script:leftovers++
        }
    }
}

if ($RemoveElevated -and -not (Test-IsAdmin) -and -not $WhatIfPreference) {
    throw '-RemoveElevated needs an elevated PowerShell (Run as administrator).'
}

# Never hold a handle on a folder we are about to delete (this script may live inside it).
Set-Location -LiteralPath $env:TEMP

# ---- 1. Restore the Windows taskbar first --------------------------------------
# Exit codes: 0 restored; 4 restored, but the config file could not be updated (it stays in
# %APPDATA% anyway); everything else means that something of Windows is still replaced.
function Invoke-Restore {
    try {
        $p = Start-Process -FilePath $installedShell -ArgumentList '--restore-taskbar' -PassThru -WindowStyle Hidden
        # Reading the handle now keeps ExitCode readable after the process ended.
        $null = $p.Handle
        if (-not $p.WaitForExit(60000)) {
            Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
            Write-Warning '--restore-taskbar did not finish within 60 s.'
            return $false
        }
        if ($p.ExitCode -in 0, 4) { return $true }
        Write-Warning "--restore-taskbar failed (exit code $($p.ExitCode))."
    } catch {
        Write-Warning "Could not run --restore-taskbar: $($_.Exception.Message)"
    }
    $false
}

$restored = $true
$haveShell = Test-Path -LiteralPath $installedShell
if (-not $haveShell) {
    Write-Host "No installed binary at $installedShell; skipping taskbar restore."
} elseif ($PSCmdlet.ShouldProcess($installedShell, 'Run --restore-taskbar')) {
    $restored = Invoke-Restore
}

# ---- 2. Stop running instances -------------------------------------------------
if ($PSCmdlet.ShouldProcess($installDir, 'Close the running AetherShell')) {
    $left = @(Stop-InstalledRole $installDir)
    if ($left.Count -gt 0) {
        $msg = "PID(s) $($left -join ', ') still running (elevated?). Exit AetherShell from the tray, then run this again."
        if ($Force) { Write-Warning $msg } else { throw $msg }
    }
    if (-not $restored) {
        # With the shell gone nobody hides the taskbar again, and the config is free.
        $restored = Invoke-Restore
    }
    if (-not $restored -and -not $Force) {
        throw ("The Windows desktop could not be restored, so nothing was removed. Sign out and in (or restart Explorer), " +
            "run `"$installedShell`" --restore-taskbar, then run this script again. -Force removes AetherShell anyway.")
    }
    if ($haveShell -and $restored) { Write-Host 'Windows taskbar restored.' -ForegroundColor Green }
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
    # Another copy's entry is not ours to remove.
    $ours = ([string]$run.GetValue('AetherShell')).IndexOf($installedShell, [StringComparison]::OrdinalIgnoreCase) -ge 0
    if ($ours -and $PSCmdlet.ShouldProcess("$runKeyPath\AetherShell", 'Remove autostart entry')) {
        Remove-ItemProperty -LiteralPath $runKeyPath -Name 'AetherShell'
        Write-Host 'Removed autostart entry.' -ForegroundColor Yellow
    }
}
foreach ($lnk in $shortcuts) {
    if (-not (Test-Path -LiteralPath $lnk)) { continue }
    if ((New-Object -ComObject WScript.Shell).CreateShortcut($lnk).TargetPath -ne $installedShell) { continue }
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

if ($script:leftovers -gt 0) {
    throw "AetherShell is not completely removed: $($script:leftovers) item(s) are still there (see above). Run this script again."
}
if ($WhatIfPreference) { return }
Write-Host 'AetherShell uninstalled.' -ForegroundColor Green
