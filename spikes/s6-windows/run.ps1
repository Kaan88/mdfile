# Build with Cargo defaults, run both host checks and both Gfx modes, and capture the
# shared-Gfx run's three HWNDs. Only the spike's windows are opened.
[CmdletBinding()]
param(
    [string] $OutDir = (Join-Path $PSScriptRoot 'target/s6-results'),
    [string] $Screenshot = (Join-Path $PSScriptRoot '../../docs/spikes/s6-windows-win.png')
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$out = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutDir)
$shot = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Screenshot)
$runDir = Join-Path $out ([DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss-fff'))
$null = New-Item -ItemType Directory -Path $runDir -Force
Write-Host "S6 logs: $runDir"

function Invoke-SpikeStep {
    param([string] $Name, [string] $Exe, [string] $CommandLine = '')

    $start = [System.Diagnostics.ProcessStartInfo]::new($Exe, $CommandLine)
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true # Hide the console, not the winit windows.
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $process = [System.Diagnostics.Process]::Start($start)
    try {
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        $timedOut = -not $process.WaitForExit(20000)
        if ($timedOut) {
            $process.Kill()
            $process.WaitForExit()
        }
        $log = $stdout.GetAwaiter().GetResult() + $stderr.GetAwaiter().GetResult()
        $log | Set-Content -Encoding utf8 -LiteralPath (Join-Path $runDir "$Name.log")
        Write-Host $log
        if ($timedOut) {
            Write-Warning "S6 step '$Name' timed out and its process was stopped."
            return $false
        }
        if ($process.ExitCode -ne 0) {
            Write-Warning "S6 step '$Name' exited with code $($process.ExitCode)."
            return $false
        }
        return $true
    }
    finally {
        $process.Dispose()
    }
}

Push-Location -LiteralPath $PSScriptRoot
try {
    cargo build --release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $metadataJson = cargo metadata --no-deps --format-version 1
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $release = Join-Path ($metadataJson | ConvertFrom-Json).target_directory 'release'
    $twice = Join-Path $release 'twice.exe'
    $windows = Join-Path $release 'windows.exe'
    $runShot = Join-Path $runDir 'three-windows.png'
    $version = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
    $platform = "Windows $($version.DisplayVersion), build $($version.CurrentBuild).$($version.UBR), $($version.EditionID)"
    Write-Host $platform
    $platform | Set-Content -Encoding utf8 -LiteralPath (Join-Path $runDir 'platform.log')

    $failed = @()
    if (-not (Invoke-SpikeStep 'twice' $twice)) { $failed += 'twice' }
    if (-not (Invoke-SpikeStep 'twice-thread' $twice 'thread')) { $failed += 'twice-thread' }
    if (-not (Invoke-SpikeStep 'windows-shared-gfx' $windows "--seconds 5 --screenshot `"$runShot`"")) {
        $failed += 'windows-shared-gfx'
    }
    if (-not (Invoke-SpikeStep 'windows-gfx-per-window' $windows '--seconds 5 --gfx-per-window')) {
        $failed += 'windows-gfx-per-window'
    }
    if (Test-Path -LiteralPath $runShot -PathType Leaf) {
        Copy-Item -LiteralPath $runShot -Destination $shot -Force
        Write-Host "Screenshot: $shot"
    }
    else {
        $failed += 'screenshot'
    }
    if ($failed.Count -gt 0) {
        Write-Warning "S6 failed: $($failed -join ', ')"
        exit 1
    }
    Write-Host 'S6 passed.'
    exit 0
}
finally {
    Pop-Location
}
