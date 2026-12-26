<#
.SYNOPSIS
    Tests Install- and Uninstall-AetherShell.ps1 in a temporary profile with a stand-in program.

.DESCRIPTION
    `LOCALAPPDATA` and `APPDATA` point into a new temp folder, autostart and shortcuts are off, and
    `aether-shell.exe` is a tiny program built here: it never touches the taskbar. An installed
    AetherShell, running or not, is left alone. Needs Windows PowerShell 5.1.
#>
[CmdletBinding()]
param()
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = Join-Path ([System.IO.Path]::GetTempPath()) ("aether-install-test-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
$local = Join-Path $root 'Local'
$roaming = Join-Path $root 'Roaming'
$src = Join-Path $root 'src'
$dir = Join-Path $local 'Programs\AetherShell'
$exe = Join-Path $dir 'aether-shell.exe'
$config = Join-Path $roaming 'AetherShell\config.v3.toml'
$log = Join-Path $root 'calls.log'
New-Item -ItemType Directory -Force -Path $local, (Split-Path $config), $src | Out-Null
$script:failed = 0

function Check([string]$What, [bool]$Ok) {
    if ($Ok) { Write-Host "[PASS] $What" -ForegroundColor Green } else { Write-Host "[FAIL] $What" -ForegroundColor Red; $script:failed++ }
}

# --restore-taskbar answers with the code in `restore.code` (default 0), one line per call.
# --guard <pid> waits for that process, then notes that it put Windows back. Else: runs until stopped.
function New-Shell([string]$Version, [string]$Path) {
    $code = @"
using System; using System.Diagnostics; using System.IO; using System.Threading;
public static class Shell$Version {
  public static int Main(string[] a) {
    string root = Environment.GetEnvironmentVariable("AETHER_TEST_ROOT");
    string log = Path.Combine(root, "calls.log");
    if (a.Length > 0 && a[0] == "--restore-taskbar") {
      string f = Path.Combine(root, "restore.code");
      string[] codes = File.Exists(f) ? File.ReadAllLines(f) : new string[] { "0" };
      File.AppendAllText(log, "restore\n");
      if (codes.Length > 1) File.WriteAllLines(f, new ArraySegment<string>(codes, 1, codes.Length - 1));
      return int.Parse(codes[0]);
    }
    if (a.Length > 1 && a[0] == "--guard") {
      try { Process.GetProcessById(int.Parse(a[1])).WaitForExit(); } catch (ArgumentException) {}
      Thread.Sleep(1500);
      File.AppendAllText(log, "guard-done\n");
      return 0;
    }
    Thread.Sleep(120000);
    return 0;
  }
}
"@
    Add-Type -TypeDefinition $code -OutputAssembly $Path -OutputType ConsoleApplication
}

function Invoke-Script([string]$Name, [string[]]$Arguments) {
    $old = $env:LOCALAPPDATA, $env:APPDATA, $env:AETHER_TEST_ROOT
    try {
        $env:LOCALAPPDATA = $local; $env:APPDATA = $roaming; $env:AETHER_TEST_ROOT = $root
        $eap = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
        $script:output = (& powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot $Name) @Arguments 2>&1 | Out-String)
        $ErrorActionPreference = $eap
        $LASTEXITCODE
    } finally {
        $env:LOCALAPPDATA, $env:APPDATA, $env:AETHER_TEST_ROOT = $old
    }
}
function Install([string[]]$More) { Invoke-Script 'Install-AetherShell.ps1' (@('-SourceDir', $src, '-NoLaunch', '-NoAutostart', '-NoShortcuts') + $More) }
function Hash([string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash }
function Calls { if (Test-Path -LiteralPath $log) { @(Get-Content -LiteralPath $log) } else { @() } }
function Start-FakeShell {
    $env:AETHER_TEST_ROOT = $root
    $shell = Start-Process -FilePath $exe -WindowStyle Hidden -PassThru
    $guard = Start-Process -FilePath $exe -ArgumentList '--guard', $shell.Id -WindowStyle Hidden -PassThru
    $shell, $guard
}

$others = @(Get-Process -Name 'aether-shell' -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
try {
    $v1 = Join-Path $root 'v1.exe'; $v2 = Join-Path $root 'v2.exe'
    New-Shell 'V1' $v1; New-Shell 'V2' $v2
    $srcExe = Join-Path $src 'aether-shell.exe'

    Copy-Item $v1 $srcExe
    Check 'fresh setup' ((Install @()) -eq 0 -and (Hash $exe) -eq (Hash $v1))
    Check 'no half copy left' (@(Get-ChildItem $dir -Recurse -Filter '*.new').Count -eq 0)
    Check 'recovery scripts are installed' (Test-Path (Join-Path $dir 'scripts\Uninstall-AetherShell.ps1'))

    Set-Content -LiteralPath $config -Value 'theme = "one"' -Encoding ascii
    $running = Start-FakeShell
    Copy-Item $v2 $srcExe -Force
    Check 'upgrade' ((Install @()) -eq 0 -and (Hash $exe) -eq (Hash $v2))
    Check 'upgrade closed the running copy' ($running[0].HasExited -and $running[1].HasExited)
    Check 'the guard finished its work' ((Calls) -contains 'guard-done')
    Check 'repair' ((Install @()) -eq 0 -and (Hash (Join-Path $dir '.prev\aether-shell.exe')) -eq (Hash $v1))

    $lock = [System.IO.File]::Open($exe, 'Open', 'Read', 'Read')
    Copy-Item $v1 $srcExe -Force
    $code = Install @()
    $lock.Close()
    Check 'an interrupted copy fails and keeps the old binary' ($code -ne 0 -and (Hash $exe) -eq (Hash $v2))
    Check 'and leaves no half copy' (@(Get-ChildItem $dir -Recurse -Filter '*.new').Count -eq 0)
    Copy-Item $v2 $srcExe -Force
    Copy-Item $v1 (Join-Path $dir '.prev\aether-shell.exe') -Force

    Set-Content -LiteralPath $config -Value 'theme = "two"' -Encoding ascii
    Check 'rollback' ((Install @('-Rollback')) -eq 0 -and (Hash $exe) -eq (Hash $v1) -and (Get-Content $config) -eq 'theme = "two"')
    Check 'rollback with settings' ((Install @('-Rollback', '-RestoreConfig')) -eq 0 -and (Get-Content $config) -eq 'theme = "one"')
    Check 'the newer settings are kept' ((Get-Content "$config.before-rollback") -eq 'theme = "two"')

    $journal = Join-Path $local 'AetherShell\taskbar-journal.json'
    New-Item -ItemType Directory -Force -Path (Split-Path $journal) | Out-Null
    Set-Content -LiteralPath $journal -Value '{}' -Encoding ascii
    Set-Content -LiteralPath (Join-Path $root 'restore.code') -Value '1' -Encoding ascii
    $code = Invoke-Script 'Uninstall-AetherShell.ps1' @()
    Check 'a failed restore stops the removal' ($code -ne 0 -and $output -notmatch 'uninstalled\.' -and $output -notmatch 'taskbar restored\.')
    Check 'program and records stay' ((Test-Path $exe) -and (Test-Path $journal))
    Check 'restore was tried twice' (@((Calls) -eq 'restore').Count -eq 2)

    Set-Content -LiteralPath (Join-Path $root 'restore.code') -Value '3', '0' -Encoding ascii
    $running = Start-FakeShell
    $code = Invoke-Script 'Uninstall-AetherShell.ps1' @()
    Check 'removal after a hung shell' ($code -eq 0 -and $output -match 'taskbar restored' -and -not (Test-Path $dir) -and -not (Test-Path $journal))
    Check 'the hung shell is gone' ($running[0].HasExited)
    Check 'settings are kept' (Test-Path $config)
    Check 'a second removal is harmless' ((Invoke-Script 'Uninstall-AetherShell.ps1' @()) -eq 0)
    Check 'purge' ((Invoke-Script 'Uninstall-AetherShell.ps1' @('-PurgeConfig')) -eq 0 -and -not (Test-Path (Split-Path $config)))

    $still = @(Get-Process -Name 'aether-shell' -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
    Check 'another AetherShell was left alone' (@($others | Where-Object { $still -notcontains $_ }).Count -eq 0)
} finally {
    Get-CimInstance Win32_Process -Filter "Name='aether-shell.exe'" | Where-Object { $_.ExecutablePath -like "$root*" } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force }
    Start-Sleep -Milliseconds 300
    Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:failed -gt 0) { Write-Host "$($script:failed) check(s) failed. Last output:`n$output"; exit 1 }
Write-Host 'All install checks passed.' -ForegroundColor Green
