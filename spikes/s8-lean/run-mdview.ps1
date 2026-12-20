# Compare the installed mdview on the same quiet Windows desktop as S8.
param(
    [string]$Mdview,
    [string]$Document = (Join-Path $PSScriptRoot '..\..\ref\markdown-viewer-rs\fixtures\showcase.md'),
    [ValidateRange(1, 100)][int]$Runs = 5,
    [ValidateRange(0, 10000)][int]$ScrollSteps = 0,
    [switch]$Preflight
)
$ErrorActionPreference = 'Stop'

if (-not $Mdview) {
    $command = Get-Command mdview.exe -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if ($command) { $Mdview = $command.Source }
    else { $Mdview = Join-Path $env:LOCALAPPDATA 'Programs\mdview\mdview.exe' }
}
$exe = Get-Item -LiteralPath $Mdview
$doc = Get-Item -LiteralPath $Document
if ($exe.PSIsContainer -or $exe.Name -ne 'mdview.exe' -or $doc.PSIsContainer -or $doc.Extension -ne '.md') {
    throw 'Pass the installed mdview.exe and a local Markdown file.'
}
$engine = Get-Item -LiteralPath (Join-Path $exe.DirectoryName 'mdview-engine.exe')
if ($engine.PSIsContainer) { throw 'The installed mdview-engine.exe must be beside mdview.exe.' }
$install = [ordered]@{
    exe = $exe.FullName
    version = $exe.VersionInfo.ProductVersion
    exe_bytes = $exe.Length
    engine_exe = $engine.FullName
    engine_exe_bytes = $engine.Length
    child_mdv_engine_removed = $true
    document = $doc.FullName
}
if ($Preflight) { $install | ConvertTo-Json; return }

if (-not ('S8MdviewJob' -as [type])) { Add-Type -Path (Join-Path $PSScriptRoot 'mdview-job.cs') }
$outDir = Join-Path $PSScriptRoot ('results\mdview-' + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss-fff'))
New-Item -ItemType Directory -Path $outDir | Out-Null
$install | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $outDir 'install.json') -Encoding UTF8
$invariant = [Globalization.CultureInfo]::InvariantCulture
$utf8 = [Text.UTF8Encoding]::new($false)

function Add-JsonLine([string]$file, $row) {
    $json = $row | ConvertTo-Json -Compress
    [IO.File]::AppendAllText((Join-Path $outDir $file), $json + [Environment]::NewLine, $utf8)
}

function Wait-JobEmpty($job, [int]$milliseconds) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    while ($job.ActiveProcesses -ne 0) {
        if ($timer.ElapsedMilliseconds -ge $milliseconds) { return $false }
        Start-Sleep -Milliseconds 25
    }
    return $true
}

function Invoke-Mdview([string]$label, [int]$steps) {
    $scratch = Join-Path $env:TEMP ('s8-mdview-' + [guid]::NewGuid())
    New-Item -ItemType Directory -Path $scratch | Out-Null
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $exe.FullName
    $start.WorkingDirectory = $scratch
    $start.UseShellExecute = $false
    $start.Arguments = '--no-session --behind "{0}"' -f $doc.FullName
    $start.EnvironmentVariables['LOCALAPPDATA'] = $scratch
    $start.EnvironmentVariables['MDVIEW_SETTINGS'] = Join-Path $scratch 'mdview.ini'
    $start.EnvironmentVariables['MDEDIT_SETTINGS'] = Join-Path $scratch 'mdedit.ini'
    $start.EnvironmentVariables.Remove('MDV_ENGINE')
    $start.EnvironmentVariables.Remove('MDVIEW_TRACE')
    if ($steps -eq 0) {
        $start.EnvironmentVariables['MDVIEW_STARTUP_TRACE'] = '1'
    } else {
        $start.EnvironmentVariables.Remove('MDVIEW_STARTUP_TRACE')
        $start.Arguments = "--scroll-steps $steps " + $start.Arguments
    }

    $log = Join-Path $outDir "$label.stderr.txt"
    $job = $null
    $process = $null
    $memory = $null
    $forced = $false
    $empty = $false
    $exitCode = $null
    $issues = @()
    try {
        $job = [S8MdviewJob]::new()
        $process = $job.Start($start, $log)
        if ($steps -eq 0) {
            $created = $process.StartTime.ToUniversalTime()
            $remaining = (3000 - ([DateTime]::UtcNow - $created).TotalMilliseconds)
            if ($remaining -gt 0) {
                $process.WaitForExit([int][Math]::Ceiling($remaining)) | Out-Null
            }
            if (-not $process.HasExited) {
                $process.Refresh()
                $sampledAt = [DateTime]::UtcNow
                $sampleMs = ($sampledAt - $created).TotalMilliseconds
                $memory = [ordered]@{
                    at_ms = [Math]::Round($sampleMs, 1)
                    timing = if ($sampleMs -gt 3100) { 'late' } elseif ($sampleMs -lt 2900) { 'early' } else { 'on_time' }
                    private_bytes = $process.PrivateMemorySize64
                    working_set_bytes = $process.WorkingSet64
                }
                $process.CloseMainWindow() | Out-Null
                $process.WaitForExit(5000) | Out-Null
            }
        } else {
            $process.WaitForExit(45000) | Out-Null
        }
    } catch {
        $issues += $_.Exception.Message
    } finally {
        if ($job) {
            try { $empty = Wait-JobEmpty $job 500 } catch { $issues += $_.Exception.Message }
            if (-not $empty) {
                $forced = $true
                try { $job.Terminate() } catch { $issues += $_.Exception.Message }
                try { $empty = Wait-JobEmpty $job 5000 } catch { $issues += $_.Exception.Message }
            }
            if (-not $empty) { $issues += 'Could not verify that the viewer and engine job exited.' }
            $job.Dispose()
        }
        if ($process) {
            if ($process.HasExited) { $exitCode = $process.ExitCode }
            $process.Dispose()
        }
    }

    if ($forced -or $exitCode -ne 0 -or $issues.Count -or -not $empty) {
        Add-JsonLine 'rejected.jsonl' ([ordered]@{
            run = $label; status = 'rejected'; exit_code = $exitCode; forced_job_cleanup = $forced
            job_empty_verified = $empty; error = $issues -join ' '; memory = $memory; stderr = $log
        })
        throw "$label failed (exit=$exitCode, forced cleanup=$forced, empty job verified=$empty). See $outDir."
    }
    $stderr = [IO.File]::ReadAllText($log)

    if ($steps -eq 0) {
        $hidden = [regex]::Match($stderr, 'mdview:\s+(\d+\.\d+) ms\s+first frame drawn and presented hidden')
        $visible = [regex]::Match($stderr, 'mdview: first frame after (\d+\.\d+) ms \((\d+) image decodes, (\d+) engine jobs\)')
        if (-not ($hidden.Success -and $visible.Success -and $memory)) {
            throw "$label did not produce both frame marks and the 3 s memory sample. See $log"
        }
        return [pscustomobject]@{
            run = $label
            first_hidden_present_ms = [double]::Parse($hidden.Groups[1].Value, $invariant)
            first_visible_present_ms = [double]::Parse($visible.Groups[1].Value, $invariant)
            engine_jobs_at_first_frame = [int]$visible.Groups[3].Value
            memory = $memory
        }
    }

    $scroll = [regex]::Match($stderr, 'mdview: ([1-9]\d*) scroll frames at .*own work: median (\d+\.\d+) ms, p90 (\d+\.\d+), max (\d+\.\d+);.*OS present (\d+\.\d+)')
    if (-not $scroll.Success) { throw "$label did not produce scroll timings. See $log" }
    return [pscustomobject]@{
        run = $label
        frames = [int]$scroll.Groups[1].Value
        own_work_p50_ms = [double]::Parse($scroll.Groups[2].Value, $invariant)
        own_work_p90_ms = [double]::Parse($scroll.Groups[3].Value, $invariant)
        own_work_max_ms = [double]::Parse($scroll.Groups[4].Value, $invariant)
        os_present_mean_ms = [double]::Parse($scroll.Groups[5].Value, $invariant)
    }
}

Invoke-Mdview 'warmup-start' 0 | Out-Null
if ($ScrollSteps) { Invoke-Mdview 'warmup-scroll' $ScrollSteps | Out-Null }
for ($i = 1; $i -le $Runs; $i++) {
    $row = Invoke-Mdview "start-$i" 0
    Add-JsonLine 'start.jsonl' $row
    $row | Format-Table run, first_hidden_present_ms, first_visible_present_ms,
        @{n='Memory sample';e={$_.memory.timing}},
        @{n='Private MiB at 3 s';e={if ($_.memory.timing -eq 'on_time') {[Math]::Round($_.memory.private_bytes / 1MB, 2)}}},
        @{n='Working set MiB at 3 s';e={if ($_.memory.timing -eq 'on_time') {[Math]::Round($_.memory.working_set_bytes / 1MB, 2)}}}
    if ($ScrollSteps) {
        $scrollRow = Invoke-Mdview "scroll-$i" $ScrollSteps
        Add-JsonLine 'scroll.jsonl' $scrollRow
        $scrollRow | Format-Table
    }
}
"Raw mdview traces and results in $outDir"
