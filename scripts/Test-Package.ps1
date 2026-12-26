<#
.SYNOPSIS
    Checks a release archive as a user gets it: hashes, contents, versions, and a setup and removal
    from the extracted files in a temporary profile. Starts no shell and touches no desktop setting.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Zip,
    [Parameter(Mandatory)][string]$Sums
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$script:failed = 0
function Check([string]$What, [bool]$Ok) {
    if ($Ok) { Write-Host "[PASS] $What" -ForegroundColor Green } else { Write-Host "[FAIL] $What" -ForegroundColor Red; $script:failed++ }
}
function Hash([string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() }

$root = Join-Path ([System.IO.Path]::GetTempPath()) ('aether-package-test-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
$out = Join-Path $root 'out'
New-Item -ItemType Directory -Force -Path $out, "$root\Local", "$root\Roaming" | Out-Null
$old = $env:LOCALAPPDATA, $env:APPDATA
try {
    $want = @{}
    foreach ($line in Get-Content -LiteralPath $Sums) { $h, $n = $line -split '\s+', 2; $want[$n] = $h }
    Check 'archive hash' ($want[(Split-Path -Leaf $Zip)] -eq (Hash $Zip))
    Expand-Archive -LiteralPath $Zip -DestinationPath $out

    $expected = 'aether-elevated.exe', 'aether-shell.exe', 'assets\Snow.ico', 'LICENSE', 'README.md', 'RECOVERY.md',
        'scripts\Debloat-Windows11.ps1', 'scripts\Install-AetherShell.ps1', 'scripts\Restore-Windows11.ps1',
        'scripts\Uninstall-AetherShell.ps1', 'scripts\Verify-AetherShell-Live.ps1', 'SECURITY.md', 'THIRD-PARTY-LICENSES.txt'
    $base = (Get-Item -LiteralPath $out).FullName
    $found = @(Get-ChildItem -LiteralPath $out -Recurse -File | ForEach-Object { $_.FullName.Substring($base.Length + 1) })
    $diff = @(Compare-Object ($expected | Sort-Object) ($found | Sort-Object) | ForEach-Object { "$($_.SideIndicator) $($_.InputObject)" })
    Check "exactly the expected files $($diff -join '; ')" ($diff.Count -eq 0)

    $tag = [regex]::Match((Split-Path -Leaf $Zip), 'v(\d+\.\d+(\.\d+)?)').Groups[1].Value
    foreach ($exe in 'aether-shell.exe', 'aether-elevated.exe') {
        $path = Join-Path $out $exe
        Check "$exe hash" ($want[$exe] -eq (Hash $path))
        $v = (Get-Item -LiteralPath $path).VersionInfo
        Check "$exe version $($v.ProductVersion)" ($v.ProductName -eq 'Snow' -and "$($v.ProductVersion).".StartsWith("$tag."))
    }

    $env:LOCALAPPDATA = "$root\Local"; $env:APPDATA = "$root\Roaming"
    $ErrorActionPreference = 'Continue'
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$out\scripts\Install-AetherShell.ps1" -NoLaunch -NoAutostart -NoShortcuts 2>&1 | Out-Host
    $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    $dir = "$root\Local\Programs\AetherShell"
    Check 'setup from the archive' ($code -eq 0 -and (Hash "$dir\aether-shell.exe") -eq $want['aether-shell.exe'])
    Check 'removal script and icon are installed' ((Test-Path "$dir\scripts\Uninstall-AetherShell.ps1") -and (Test-Path "$dir\Snow.ico"))
    Check 'the helper is not in a user folder' (-not (Test-Path "$dir\aether-elevated.exe"))
} finally {
    $env:LOCALAPPDATA, $env:APPDATA = $old
    Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:failed) { Write-Host "$($script:failed) check(s) failed."; exit 1 }
Write-Host 'Package checks passed.' -ForegroundColor Green
