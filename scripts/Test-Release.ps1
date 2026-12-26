<#
.SYNOPSIS
    Runs every release check of docs/release-plan.md that needs no installed shell, one after the
    other, and keeps the complete logs.

.DESCRIPTION
    Timing checks need a quiet PC: close games, recorders, virtual machines and other builds first.
    The script warns when the CPU is busy. A benchmark that ran zero tests counts as failed.

.PARAMETER Rounds
    How many times in a row each timing check must pass (default 3).
#>
[CmdletBinding()]
param(
    [ValidateRange(1, 20)][int]$Rounds = 3,
    [switch]$SkipTiming,
    [string]$LogDir = ''
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $LogDir) { $LogDir = Join-Path $repo ("target\release-checks\" + (Get-Date -Format 'yyyyMMdd-HHmmss')) }
New-Item -ItemType Directory -Force -Path $LogDir | Out-Null
$script:results = @()

function Step([string]$Name, [string[]]$Command, [switch]$Tests) {
    $log = Join-Path $LogDir (($Name -replace '[^\w-]+', '-') + '.log')
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $eap = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    $exe, $rest = $Command
    & $exe @rest 2>&1 | ForEach-Object { "$_" } | Set-Content -LiteralPath $log -Encoding utf8
    $code = $LASTEXITCODE
    $ErrorActionPreference = $eap
    $ran = 0
    foreach ($m in [regex]::Matches((Get-Content -LiteralPath $log -Raw), 'test result: \w+\. (\d+) passed')) { $ran += [int]$m.Groups[1].Value }
    $ok = $code -eq 0 -and (-not $Tests -or $ran -gt 0)
    $script:results += [pscustomobject]@{ Check = $Name; Result = $(if ($ok) { 'pass' } else { 'FAIL' }); Exit = $code; Tests = $ran; Seconds = [int]$clock.Elapsed.TotalSeconds }
    Write-Host ("[{0}] {1} ({2} tests, {3} s)" -f $(if ($ok) { 'PASS' } else { 'FAIL' }), $Name, $ran, [int]$clock.Elapsed.TotalSeconds) -ForegroundColor $(if ($ok) { 'Green' } else { 'Red' })
}

Push-Location -LiteralPath $repo
try {
    "commit $(git rev-parse HEAD), local changes: $(@(git status --porcelain).Count) files`r`n$((rustc -vV) -join "`r`n")`r`nWindows $([Environment]::OSVersion.Version)`r`n$((powercfg /getactivescheme) -join '')" |
        Set-Content -LiteralPath (Join-Path $LogDir 'environment.txt') -Encoding utf8
    Step 'check' @('cargo', 'check', '--workspace', '--all-targets', '--locked')
    Step 'tests' @('cargo', 'test', '--workspace', '--locked', '--no-fail-fast') -Tests
    Step 'release build' @('cargo', 'build', '--release', '--workspace', '--locked')
    Step 'imports' @('cargo', 'test', '--release', '-p', 'aether-shell', '--test', 'pe_imports', '--locked') -Tests
    Step 'install scripts' @('powershell.exe', '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "$PSScriptRoot\Test-InstallScripts.ps1")
    if (-not $SkipTiming) {
        $busy = (Get-Counter '\Processor(_Total)\% Processor Time' -SampleInterval 5 -MaxSamples 1).CounterSamples[0].CookedValue
        "CPU before timing checks: $([math]::Round($busy, 1))%" | Add-Content -LiteralPath (Join-Path $LogDir 'environment.txt')
        if ($busy -gt 10) { Write-Warning ("The CPU is {0:N0}% busy with other work: a failed timing check proves nothing now." -f $busy) }
        for ($i = 1; $i -le $Rounds; $i++) {
            Step "redraw $i" @('cargo', 'test', '--release', '-p', 'aether-ui', '--locked', '--', '--test-threads=1', '--nocapture') -Tests
            Step "search $i" @('cargo', 'test', '--release', '-p', 'aether-files', '--locked', '--', '--nocapture', 'query_latency_three_million') -Tests
            Step "search classes $i" @('cargo', 'test', '--release', '-p', 'aether-files', '--locked', '--', '--ignored', '--nocapture', 'query_classes') -Tests
            Step "lens $i" @('cargo', 'test', '--release', '-p', 'aether-lens', '--locked', '--', '--ignored', '--nocapture', 'compose_4k') -Tests
            Step "response $i" @('cargo', 'test', '--release', '-p', 'aether-shell', '--bin', 'aether-shell', '--locked', '--', '--ignored', '--nocapture', 'p3_response') -Tests
        }
    }
} finally { Pop-Location }
$script:results | Format-Table -AutoSize | Out-String | Tee-Object -FilePath (Join-Path $LogDir 'summary.txt') | Write-Host
Write-Host "Logs: $LogDir"
if (@($script:results | Where-Object { $_.Result -ne 'pass' }).Count) { exit 1 }
