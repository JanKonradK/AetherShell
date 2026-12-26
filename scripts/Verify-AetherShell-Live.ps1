<#
.SYNOPSIS
    Automated + guided Default-desktop verification gate script for AetherShell.
.DESCRIPTION
    The strict gates (Medium IL, no vendor GPU DLLs, memory / handle budgets, idle CPU) apply to
    the main shell only: the `aether-shell` process that owns the `AetherShellBar` window. Other
    `aether-shell` processes (guard, Lens and other roles) are listed as a census
    with warnings, never failures.
.PARAMETER IdleCpu
    Also measure idle CPU: the TotalProcessorTime delta over -IdleSeconds must average
    <= 0.5% of one logical CPU. Leave the desktop untouched while it runs. With AETHER_DIAG=1 set
    for the shell, the last diag.log counter lines are printed too.
.PARAMETER IdleSeconds
    Idle measurement window in seconds (default 120).
#>
[CmdletBinding()]
param(
    [int]$SoakSeconds = 12,
    [switch]$SkipLaunch,
    [switch]$IdleCpu,
    [ValidateRange(10, 3600)]
    [int]$IdleSeconds = 120
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$installDir = Join-Path $env:LOCALAPPDATA 'Programs\AetherShell'
$exePath    = Join-Path $installDir 'aether-shell.exe'
$retiredExe = Join-Path $installDir 'aether-lens.exe'
$cfgDir     = Join-Path $env:APPDATA 'AetherShell'
$v3Cfg      = Join-Path $cfgDir 'config.v3.toml'
$legacyCfg  = Join-Path $cfgDir 'config.toml'
$journal    = Join-Path (Join-Path $env:LOCALAPPDATA 'AetherShell') 'taskbar-journal.json'

if (-not (Test-Path -LiteralPath $exePath)) {
    throw "Installed binary missing: $exePath"
}
if (Test-Path -LiteralPath $retiredExe) {
    throw "Standalone aether-lens.exe was NOT retired at $retiredExe"
}
Write-Host "[PASS] Installed single-EXE present; standalone aether-lens.exe retired." -ForegroundColor Green

$runVal = (Get-ItemProperty -LiteralPath 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name 'AetherShell' -ErrorAction SilentlyContinue).AetherShell
Write-Host "[INFO] HKCU\Run\AetherShell = $runVal"
Write-Host "[INFO] config.v3.toml present: $(Test-Path -LiteralPath $v3Cfg) | legacy config.toml present: $(Test-Path -LiteralPath $legacyCfg)"
Write-Host "[INFO] Taskbar journal leftover present: $(Test-Path -LiteralPath $journal)"

if (-not ('AetherTokenIl' -as [type])) {
    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class AetherTokenIl {
    [DllImport("advapi32.dll", SetLastError = true)]
    static extern bool OpenProcessToken(IntPtr ProcessHandle, uint DesiredAccess, out IntPtr TokenHandle);
    [DllImport("advapi32.dll", SetLastError = true)]
    static extern bool GetTokenInformation(IntPtr TokenHandle, int TokenInformationClass, IntPtr TokenInfo, uint TokenInfoLength, out uint ReturnLength);
    [DllImport("advapi32.dll", SetLastError = true)]
    static extern IntPtr GetSidSubAuthority(IntPtr pSid, uint nSubAuthority);
    [DllImport("advapi32.dll", SetLastError = true)]
    static extern IntPtr GetSidSubAuthorityCount(IntPtr pSid);
    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr h);
    public static int GetIntegrityRid(IntPtr procHandle) {
        IntPtr tok;
        if (!OpenProcessToken(procHandle, 0x0008, out tok)) return -1;
        try {
            uint len = 0;
            GetTokenInformation(tok, 25, IntPtr.Zero, 0, out len);
            if (len == 0) return -2;
            IntPtr buf = Marshal.AllocHGlobal((int)len);
            try {
                if (!GetTokenInformation(tok, 25, buf, len, out len)) return -3;
                IntPtr sid = Marshal.ReadIntPtr(buf, 0);
                byte count = Marshal.ReadByte(GetSidSubAuthorityCount(sid));
                int rid = Marshal.ReadInt32(GetSidSubAuthority(sid, (uint)(count - 1)));
                return rid;
            } finally { Marshal.FreeHGlobal(buf); }
        } finally { CloseHandle(tok); }
    }
}
"@
}

if (-not ('AetherShellMain' -as [type])) {
    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class AetherShellMain {
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr FindWindowW(string lpClassName, string lpWindowName);
    [DllImport("user32.dll", SetLastError = true)]
    static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);
    // PID of the process that owns the top bar window (the main shell); 0 when there is none.
    public static int BarPid() {
        IntPtr bar = FindWindowW("AetherShellBar", null);
        if (bar == IntPtr.Zero) return 0;
        uint pid;
        GetWindowThreadProcessId(bar, out pid);
        return (int)pid;
    }
}
"@
}

function Get-MainShell {
    $barPid = [AetherShellMain]::BarPid()
    if ($barPid -eq 0) { return $null }
    Get-Process -Id $barPid -ErrorAction SilentlyContinue | Where-Object { $_.ProcessName -eq 'aether-shell' }
}

# Every other aether-shell process is a role subprocess (or a stray): reported, never failed.
function Write-ProcessCensus([int]$MainPid) {
    $others = @(Get-Process -Name 'aether-shell' -ErrorAction SilentlyContinue | Where-Object { $_.Id -ne $MainPid })
    if ($others.Count -eq 0) {
        Write-Host "[INFO] Census: no other aether-shell processes."
    }
    foreach ($o in $others) {
        $notes = @()
        try {
            $o.Refresh()
            $notes += ("{0:N1} MB private, {1} handles" -f ($o.PrivateMemorySize64 / 1MB), $o.HandleCount)
            $rid = [AetherTokenIl]::GetIntegrityRid($o.Handle)
            if ($rid -ne 0x2000) { $notes += ("IL 0x{0:X} (expected Medium)" -f $rid) }
            $gpu = @($o.Modules | Where-Object { $_.ModuleName -match '^(amd|ati|nv|ig)' })
            if ($gpu.Count -gt 0) { $notes += "GPU DLLs: $($gpu.ModuleName -join ', ')" }
        } catch {
            $notes += "not inspectable ($($_.Exception.Message))"
        }
        Write-Warning ("Census: aether-shell PID {0} is not the main shell: {1}" -f $o.Id, ($notes -join ' | '))
    }
    # Everything AetherShell runs, together (private bytes, not working set).
    $group = @(Get-Process -Name 'aether-shell', 'aether-elevated' -ErrorAction SilentlyContinue)
    $priv = ($group | Measure-Object -Property PrivateMemorySize64 -Sum).Sum / 1MB
    $hnd = ($group | Measure-Object -Property HandleCount -Sum).Sum
    Write-Host ("[INFO] Process group: {0} process(es), {1:N1} MB private, {2} handles" -f $group.Count, $priv, $hnd)
}

$existing = Get-MainShell
$strays = @(Get-Process -Name 'aether-shell' -ErrorAction SilentlyContinue)
if (-not $existing -and $strays.Count -gt 0) {
    Write-Warning "aether-shell is running (PID $($strays.Id -join ', ')) but no process owns an AetherShellBar window."
}
if ($existing) {
    $canInspect = $true
    try {
        $null = $existing.Modules
        $rid = [AetherTokenIl]::GetIntegrityRid($existing.Handle)
        if ($rid -ge 0x3000) { $canInspect = $false }
    } catch {
        $canInspect = $false
    }
    if (-not $canInspect) {
        throw "Existing aether-shell PID $($existing.Id) is running elevated / High IL and holds Global\AetherShellSingleInstance. Exit it via tray -> 'Exit AetherShell' first, then re-run Verify-AetherShell-Live.ps1."
    }
}

$proc = $existing
$startedHere = $false
if (-not $proc -and -not $SkipLaunch) {
    $launched = Start-Process -FilePath $exePath -PassThru
    $startedHere = $true
    # The main shell is whoever creates the bar (normally the process just started).
    $deadline = (Get-Date).AddSeconds(15)
    while (-not $proc -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 250
        $proc = Get-MainShell
        $launched.Refresh()
        if ($launched.HasExited -and -not $proc) {
            throw "aether-shell exited before showing its bar (code $($launched.ExitCode))"
        }
    }
    if (-not $proc) {
        throw "aether-shell PID $($launched.Id) started but no AetherShellBar window appeared within 15 s"
    }
    if ($proc.Id -ne $launched.Id) {
        Write-Warning "The bar belongs to PID $($proc.Id), not the launched PID $($launched.Id); verifying PID $($proc.Id)."
    }
}
if ($proc) {
    Write-Host "[INFO] Main shell: PID $($proc.Id) (owns AetherShellBar)"
}

if ($proc) {
    $samples = @()
    $step = [Math]::Max(1, [int]($SoakSeconds / 3))
    for ($i = 1; $i -le 3; $i++) {
        Start-Sleep -Seconds $step
        $proc.Refresh()
        if ($proc.HasExited) {
            throw "aether-shell exited unexpectedly with code $($proc.ExitCode)"
        }
        $privMb = [Math]::Round($proc.PrivateMemorySize64 / 1MB, 2)
        $handles = $proc.HandleCount
        $samples += [PSCustomObject]@{ Sample = $i; PrivateMB = $privMb; Handles = $handles }
    }
    $samples | Format-Table -AutoSize

    $rid = [AetherTokenIl]::GetIntegrityRid($proc.Handle)
    if ($rid -ne 0x2000) {
        throw ("Process Integrity Level MUST be Medium (0x2000); observed 0x{0:X}" -f $rid)
    }
    $gpuMods = @($proc.Modules | Where-Object { $_.ModuleName -match '^(amd|ati|nv|ig)' })
    if ($gpuMods.Count -gt 0) {
        throw "Forbidden vendor GPU DLLs loaded: $($gpuMods.ModuleName -join ', ')"
    }
    $maxPriv = ($samples | Measure-Object -Property PrivateMB -Maximum).Maximum
    $maxHnd  = ($samples | Measure-Object -Property Handles -Maximum).Maximum
    if ($maxPriv -gt 300) {
        throw "Private memory exceeded hard cap 300 MB: $maxPriv MB"
    }
    if ($maxHnd -gt 850) {
        throw "HandleCount exceeded 850 budget: $maxHnd"
    }
    Write-Host "[PASS] Integrity=Medium (0x2000) | 0 amd*/ati*/nv*/ig* GPU driver DLLs | Peak private memory: $maxPriv MB (<=220 target) | Peak Handles: $maxHnd (<=850)" -ForegroundColor Green
    Write-ProcessCensus -MainPid $proc.Id

    if ($IdleCpu) {
        $cores = [Environment]::ProcessorCount
        Write-Host "[INFO] Idle CPU: measuring $IdleSeconds s on $cores logical CPUs (do not touch the desktop)..."
        $proc.Refresh()
        $cpu0 = $proc.TotalProcessorTime
        $clock = [Diagnostics.Stopwatch]::StartNew()
        Start-Sleep -Seconds $IdleSeconds
        $proc.Refresh()
        if ($proc.HasExited) {
            throw "aether-shell exited during the idle CPU window with code $($proc.ExitCode)"
        }
        $cpuDelta = $proc.TotalProcessorTime - $cpu0
        $wallSec = $clock.Elapsed.TotalSeconds
        $pctOneCpu = 100.0 * $cpuDelta.TotalSeconds / $wallSec
        $pctAll = $pctOneCpu / $cores
        $summary = "CPU delta {0:N0} ms over {1:N1} s | {2:N3}% of one logical CPU | {3:N4}% of all {4}" -f $cpuDelta.TotalMilliseconds, $wallSec, $pctOneCpu, $pctAll, $cores
        $diagLog = Join-Path (Join-Path $env:LOCALAPPDATA 'AetherShell') 'diag.log'
        if (Test-Path -LiteralPath $diagLog) {
            Write-Host "[INFO] AETHER_DIAG counters (last lines of $diagLog):"
            Get-Content -LiteralPath $diagLog -Tail 3 | ForEach-Object { Write-Host "       $_" }
        } else {
            Write-Host "[INFO] No diag.log (start the shell with AETHER_DIAG=1 for paint / pacer counters)."
        }
        if ($pctOneCpu -gt 0.5) {
            throw "Idle CPU above 0.5% of one logical CPU: $summary"
        }
        Write-Host "[PASS] Idle $summary (<= 0.5%)" -ForegroundColor Green
    }

    if ($startedHere) {
        $null = $proc.CloseMainWindow()
        $null = $proc.WaitForExit(5000)
        if (-not $proc.HasExited) {
            Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
        }
    }
} elseif ($IdleCpu) {
    Write-Warning "-IdleCpu skipped: no running aether-shell (and -SkipLaunch was given)."
}

Write-Host "`nInteractive Default-Desktop Checklist (verify visually on active session):" -ForegroundColor Cyan
Write-Host "  1. Settings (right-click tray -> AetherShell Settings): 880x640, non-topmost, search, Bar Composer live reorder/icon picker."
Write-Host "  2. AppBar edge reservation & dynamic island + zero circles across Bar, Hub (780x620), Gaming tab, Captures lightbox."
Write-Host "  3. Opt-in features (OFF by default): Win tap -> Start Deck, Win+S -> Search (while Win+Shift+S / Alt+Tab / Win+Tab work untouched)."
Write-Host "  4. Opt-in Taskbar AutoHide/Replace with 10s Keep/Revert guard & Win+N Notification Center."
Write-Host "  5. Floating App Dock (Win+Alt+D), Outer/Seam Hot Corners, and OBS Replay Ready non-game-monitor toast."
