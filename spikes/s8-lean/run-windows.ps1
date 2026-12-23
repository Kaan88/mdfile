# S8 Windows runner. Build s8-lean and s8-gen with cargo build --release first.
# Warm takes one discarded warm-up plus the requested starts per size.
# AfterReboot allows one start per boot and requires a prepared fixture.
# Flushed requires administrator PowerShell and a successful RAMMap flush before each start.
param(
    [ValidateSet('Warm', 'Flushed', 'AfterReboot')][string]$Mode = 'Warm',
    [ValidateRange(1, 100)][int]$Runs = 5,
    [int[]]$Entries = @(),
    [string]$Data = (Join-Path $env:LOCALAPPDATA 'mdfile-spikes\s8-data'),
    [string]$Bin = (Join-Path $PSScriptRoot 'target\release'),
    [string]$RamMap = '',
    [ValidateRange(1, 600)][int]$TimeoutSeconds = 75,
    [switch]$Smoke
)
$ErrorActionPreference = 'Stop'
$exe = Join-Path $Bin 's8-lean.exe'
$gen = Join-Path $Bin 's8-gen.exe'
$resDir = Join-Path $PSScriptRoot 'results'

if ($Smoke) {
    if ($Mode -ne 'Warm' -or $Entries.Count -or $PSBoundParameters.ContainsKey('Runs')) {
        throw '-Smoke selects one 1,000-entry start. Omit -Mode, -Entries and -Runs.'
    }
    $Entries = @(1000)
    $Runs = 1
} elseif ($Mode -eq 'AfterReboot') {
    if ($Entries.Count -ne 1) { throw '-Mode AfterReboot needs exactly one -Entries value, e.g. -Entries 1000.' }
    if ($PSBoundParameters.ContainsKey('Runs') -and $Runs -ne 1) { throw '-Mode AfterReboot allows one start per boot.' }
    $Runs = 1
} elseif ($Entries.Count -eq 0) {
    $Entries = @(1000, 100000)
}
if (@($Entries | Where-Object { $_ -le 0 }).Count -or
    @($Entries | Sort-Object -Unique).Count -ne $Entries.Count) {
    throw '-Entries needs distinct positive counts.'
}

function Get-DataDirectory([string]$path) {
    $path = [IO.Path]::GetFullPath($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($path))
    if ($path -match '^\\\\[?.]\\' -or $path -match '(?:^|[\\/])[^\\/]+[. ](?:[\\/]|$)') {
        throw 'Use a normal Windows filesystem path for -Data.'
    }
    $root = [IO.Path]::GetPathRoot($path)
    $path = $path.TrimEnd('\', '/')
    $protected = @($root, $env:USERPROFILE, [Environment]::GetFolderPath('UserProfile'),
        [Environment]::GetFolderPath('MyDocuments'), [Environment]::GetFolderPath('DesktopDirectory'))
    if ($env:USERPROFILE) {
        $protected += (Join-Path $env:USERPROFILE 'Documents'), (Join-Path $env:USERPROFILE 'Desktop')
    }
    foreach ($folder in $protected) {
        if ($folder -and $path -eq $folder.TrimEnd('\', '/')) {
            throw 'Choose a dedicated -Data folder. Drive roots, the profile, Documents and Desktop are refused.'
        }
    }
    # Reject aliases through junctions and symlinks, including any existing parent.
    for ($part = [IO.DirectoryInfo]::new($path); $part; $part = $part.Parent) {
        if (Test-Path -LiteralPath $part.FullName) {
            $item = Get-Item -LiteralPath $part.FullName -Force
            if (-not $item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                throw "Fixture path contains a reparse point or a file: $($item.FullName)"
            }
        }
    }
    return $path
}
$Data = Get-DataDirectory $Data

foreach ($f in $exe, $gen) {
    if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { throw "Missing $f. Run: cargo build --release" }
}
$exe = (Get-Item -LiteralPath $exe).FullName
if ($Mode -eq 'Flushed') {
    if (-not $RamMap -or -not (Test-Path -LiteralPath $RamMap -PathType Leaf)) {
        throw '-Mode Flushed needs -RamMap <path to RAMMap64.exe>'
    }
    $RamMap = (Get-Item -LiteralPath $RamMap).FullName
    $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $admin) { throw 'RAMMap needs an administrator PowerShell for -Mode Flushed' }
}
$boot = (Get-CimInstance Win32_OperatingSystem).LastBootUpTime
$upMin = [math]::Round(((Get-Date) - $boot).TotalMinutes, 1)
$bootKey = $boot.ToUniversalTime().ToString('o')
$seriesMode = if ($Smoke) { 'smoke' } else { $Mode.ToLowerInvariant() }
$series = [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss-fff') + '-' + [guid]::NewGuid().ToString('N').Substring(0, 8)
New-Item -ItemType Directory -Force -Path $resDir | Out-Null
$out = Join-Path $resDir "windows-$seriesMode-$series.jsonl"
$rejected = Join-Path $resDir "windows-$seriesMode-$series.rejected.jsonl"
$utf8 = [Text.UTF8Encoding]::new($false)

if ($Mode -eq 'AfterReboot') {
    # This mode checks fixture metadata and leaves the entries unread until the app starts.
    $boots = Join-Path $resDir 'afterreboot-boots.txt'
    if ((Test-Path -LiteralPath $boots) -and ((Get-Content -LiteralPath $boots) -contains $bootKey)) {
        throw "Already ran after this boot ($bootKey). Reboot first: a second start is warm."
    }
    if ($upMin -gt 30) { Write-Warning "Up for $upMin min: this may no longer be a cold start after boot." }
    $d = Join-Path $Data "e$($Entries[0])"
    if (-not (Test-Path -LiteralPath $d -PathType Container)) { throw "Missing fixture $d. Generate it before rebooting." }
    Get-DataDirectory $d | Out-Null
    Add-Content -LiteralPath $boots -Value $bootKey
} else {
    foreach ($n in $Entries) {
        $d = Join-Path $Data "e$n"
        if (-not (Test-Path -LiteralPath $d)) {
            & $gen $d $n | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "s8-gen failed for $n entries (exit code $LASTEXITCODE)" }
        }
        Get-DataDirectory $d | Out-Null
        $got = @(Get-ChildItem -LiteralPath $d -Force).Count
        if ($got -ne $n) { throw "$d has $got entries, expected $n. Choose another fixture directory." }
    }
}

function Write-Rejection($n, $i, $label, $reason, $detail, $exitCode, $stdout) {
    $row = [ordered]@{
        status = 'rejected'
        reason = $reason
        detail = $detail
        series = $series
        label = $label
        entries = $n
        run = $i
        exit_code = $exitCode
        stdout = $stdout
    } | ConvertTo-Json -Compress
    [IO.File]::AppendAllText($rejected, $row + [Environment]::NewLine, $utf8)
    Write-Warning "run $i ($n entries) rejected ($reason). $detail"
}

function Stop-Child($process) {
    $issues = @()
    try { $process.Kill() } catch { $issues += $_.Exception.Message }
    $stopped = $false
    try { $stopped = $process.WaitForExit(5000) } catch { $issues += $_.Exception.Message }
    if (-not $stopped) { $issues += "Could not confirm child PID $($process.Id) exited within five seconds." }
    [pscustomobject]@{stopped = $stopped; detail = $issues -join ' '}
}

function Invoke-One([string]$dir, [int]$n, [int]$i, [string]$extra, [bool]$record = $true) {
    $label = "windows mode=$seriesMode series=$series entries=$n run=$i uptime_min=$upMin boot=$bootKey $extra"
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $exe
    $start.Arguments = '--dir "{0}" --expect {1} --label "{2}"' -f $dir, $n, $label
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $p = $null
    $exitCode = $null
    $stdout = $null
    $reason = $null
    $detail = $null
    $cleanup = $null
    try {
        $p = [Diagnostics.Process]::Start($start)
        $capture = $p.StandardOutput.ReadToEndAsync()
        if (-not $p.WaitForExit($TimeoutSeconds * 1000)) {
            $reason = 'launcher_timeout'
            $detail = "Run exceeded $TimeoutSeconds seconds."
        } else {
            $exitCode = $p.ExitCode
            if ($capture.Wait(5000)) {
                $stdout = $capture.Result.Trim()
            } else {
                $reason = 'stdout_timeout'
                $detail = 'Standard output remained open after process exit.'
            }
        }
    } catch {
        $reason = 'launcher_error'
        $detail = $_.Exception.Message
    } finally {
        if ($p) {
            if ($null -eq $exitCode) {
                $cleanup = Stop-Child $p
                if ($cleanup.detail) { $detail += " $($cleanup.detail)" }
                if ($cleanup.stopped) { $exitCode = $p.ExitCode }
            }
            $p.Dispose()
        }
    }

    if (-not $reason) {
        $line = ($stdout -split '\r?\n' | Where-Object { $_.StartsWith('{') } | Select-Object -Last 1)
        if (-not $line) {
            $reason = 'missing_json'
            $detail = 'The process exited without a JSON result.'
        } else {
            try { $r = $line | ConvertFrom-Json } catch {
                $reason = 'invalid_json'
                $detail = $_.Exception.Message
            }
        }
    }
    if (-not $reason -and ($exitCode -ne 0 -or $r.status -ne 'ok' -or $r.read_entries -ne $n)) {
        $reason = 'invalid_run'
        $detail = "Exit code $exitCode, app status $($r.status). $($r.error)"
    }
    if (-not $reason -and (-not $r.start_known -or
        $null -eq $r.mem.private_bytes -or $null -eq $r.mem.working_set_bytes -or
        $null -eq $r.mem_after_list.private_bytes -or $null -eq $r.mem_after_list.working_set_bytes -or
        $null -eq $r.peak.private_bytes -or $null -eq $r.peak.working_set_bytes -or
        $null -eq $r.mem.at_ms -or $r.mem.timing -notin @('on_time', 'early', 'late') -or
        $null -eq $r.frames.list_in_first_two_frames -or $r.scroll.frames -le 0 -or
        $null -eq $r.scroll.frames_le_8ms -or $null -eq $r.scroll_present_failures -or
        $r.scroll_attempted_frames -ne ($r.scroll.frames + $r.scroll_present_failures))) {
        $reason = 'missing_measurement'
        $detail = 'Required clock, frame, scroll or memory measurements are missing.'
    }
    if ($reason) {
        Write-Rejection $n $i $label $reason $detail $exitCode $stdout
        if ($cleanup -and -not $cleanup.stopped) { throw "Aborted S8 series $series. $($cleanup.detail) See $rejected" }
        return $null
    }
    if ($record) { [IO.File]::AppendAllText($out, $line + [Environment]::NewLine, $utf8) }
    return $r
}

function Invoke-Flush([int]$n, [int]$i) {
    foreach ($sw in '-Ew', '-Es', '-Em', '-Et', '-E0') {
        $p = $null
        $reason = $null
        $detail = $null
        $exitCode = $null
        $cleanup = $null
        try {
            $p = Start-Process -FilePath $RamMap -ArgumentList $sw -WindowStyle Hidden -PassThru
            if (-not $p.WaitForExit($TimeoutSeconds * 1000)) {
                $reason = 'rammap_timeout'
                $detail = 'RAMMap exceeded the timeout.'
            } else {
                $exitCode = $p.ExitCode
                if ($exitCode -ne 0) {
                    $reason = 'rammap_failed'
                    $detail = 'RAMMap returned an error.'
                }
            }
        } catch {
            $reason = 'rammap_error'
            $detail = $_.Exception.Message
        } finally {
            if ($p) {
                if ($null -eq $exitCode) {
                    $cleanup = Stop-Child $p
                    if ($cleanup.detail) { $detail += " $($cleanup.detail)" }
                }
                $p.Dispose()
            }
        }
        if ($reason) {
            Write-Rejection $n $i "RAMMap $sw" $reason $detail $exitCode $null
            if ($cleanup -and -not $cleanup.stopped) { throw "Aborted S8 series $series. $($cleanup.detail) See $rejected" }
            return $false
        }
        Start-Sleep -Milliseconds 300
    }
    Start-Sleep -Seconds 2
    return $true
}

$all = @{}
foreach ($n in $Entries) {
    $dir = Join-Path $Data "e$n"
    $all[$n] = @()
    if ($Mode -eq 'Warm' -and -not $Smoke) { Invoke-One $dir $n 0 'discarded=1' $false | Out-Null }
    for ($i = 1; $i -le $Runs; $i++) {
        if ($Mode -eq 'Flushed' -and -not (Invoke-Flush $n $i)) { break }
        $cache = switch ($Mode) {
            'AfterReboot' { 'cold=reboot' }
            'Flushed' { 'cold=flushed' }
            'Warm' { 'cold=false' }
        }
        $r = Invoke-One $dir $n $i $cache
        if ($r) { $all[$n] += $r }
    }
}

function Med($v) {
    $s = @($v | Sort-Object)
    if ($s.Count -eq 0) { return $null }
    $mid = [int][math]::Floor($s.Count / 2)
    if ($s.Count % 2) { return $s[$mid] }
    return ($s[$mid - 1] + $s[$mid]) / 2.0
}
function Show($name, $v, $unit) {
    $v = @($v | Where-Object { $_ -ne $null })
    if ($v.Count -eq 0) { return }
    $w = ($v | Measure-Object -Maximum).Maximum
    '  {0,-29} median {1,9:N1}  worst {2,9:N1} {3}  (n={4})' -f $name, (Med $v), $w, $unit, $v.Count
}
$shortfall = foreach ($n in $Entries) {
    if ($all[$n].Count -lt $Runs) { "$n entries: $($all[$n].Count)/$Runs valid" }
}
foreach ($n in $Entries) {
    $rs = $all[$n]
    if ($rs.Count -eq 0) { continue }
    "entries=$n  mode=$seriesMode  series=$series"
    Show 'process start -> main' ($rs | ForEach-Object { $_.marks_ms.main }) 'ms'
    Show 'first frame presented' ($rs | ForEach-Object { $_.marks_ms.first_present }) 'ms'
    Show 'list shown' ($rs | ForEach-Object { $_.marks_ms.list_present }) 'ms'
    Show 'list after first frame' ($rs | ForEach-Object { $_.list_after_first_ms }) 'ms'
    Show 'list frames after first' ($rs | ForEach-Object { $_.frames.list_frames_after_first }) 'frames'
    $withinFrames = @($rs | Where-Object { $_.frames.list_in_first_two_frames }).Count
    $withinRefresh = @($rs | Where-Object { $_.list_within_refresh }).Count
    $warmTarget = @($rs | Where-Object { $_.frames.list_in_first_two_frames -and $_.marks_ms.first_present -le 100 }).Count
    '  {0,-29} {1} of {2} (PLAN frame requirement)' -f 'list in first two frames', $withinFrames, $rs.Count
    '  {0,-29} {1} of {2} (60 Hz diagnostic)' -f 'list within 16.7 ms', $withinRefresh, $rs.Count
    if ($n -eq 1000 -and $Mode -eq 'Warm' -and -not $Smoke) {
        '  {0,-29} {1} of {2}' -f 'met PLAN warm start target', $warmTarget, $rs.Count
    }
    Show 'read incl. worker launch' ($rs | ForEach-Object { $_.list_ms.read }) 'ms'
    Show 'worker -> UI message' ($rs | ForEach-Object { $_.list_ms.deliver }) 'ms'
    Show 'set_entries' ($rs | ForEach-Object { $_.list_ms.set_entries }) 'ms'
    Show 'memory sample timestamp' ($rs | ForEach-Object { $_.mem.at_ms }) 'ms'
    $onTime = @($rs | Where-Object { $_.mem.timing -eq 'on_time' -and $_.mem.at_ms -ge 2900 -and $_.mem.at_ms -le 3100 })
    '  {0,-29} {1} of {2} within 100 ms of 3 s' -f 'memory samples accepted', $onTime.Count, $rs.Count
    Show 'private commit at 3 s' ($onTime | ForEach-Object { $_.mem.private_bytes / 1MB }) 'MiB'
    Show 'working set at 3 s' ($onTime | ForEach-Object { $_.mem.working_set_bytes / 1MB }) 'MiB'
    Show 'private commit after list' ($rs | ForEach-Object { $_.mem_after_list.private_bytes / 1MB }) 'MiB'
    Show 'scroll file-row share' ($rs | ForEach-Object { 100 * $_.scroll.file_row_share }) '%'
    Show 'scroll cost p95' ($rs | ForEach-Object { $_.scroll.cost_ms.p95 }) 'ms'
    Show 'scroll cost p99' ($rs | ForEach-Object { $_.scroll.cost_ms.p99 }) 'ms'
    Show 'scroll cost max' ($rs | ForEach-Object { $_.scroll.cost_ms.max }) 'ms'
    Show 'failed presents' ($rs | ForEach-Object { $_.present_failures }) 'presents'
    Show 'failed scroll presents' ($rs | ForEach-Object { $_.scroll_present_failures }) 'presents'
    $pct = $rs | ForEach-Object { 100 * $_.scroll.frames_le_8ms / $_.scroll_attempted_frames }
    '  {0,-29} lowest {1,9:N1} %' -f 'attempted frames <= 8 ms', ($pct | Measure-Object -Minimum).Minimum
    '  exe size: {0:N3} MB' -f ($rs[0].exe_bytes / 1e6)
}
if (Test-Path -LiteralPath $out) { "raw lines: $out" }
if (Test-Path -LiteralPath $rejected) { "rejected lines: $rejected" }
if ($shortfall) { throw "Incomplete S8 series $series. $($shortfall -join ', ')." }
