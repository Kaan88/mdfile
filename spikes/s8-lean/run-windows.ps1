<#
S8 lean baseline, Windows runner. NOT run yet: written on Linux, never executed (no PowerShell there).
The first run on the owner's PC is its first test; expect small fixes.

Builds nothing. Run `cargo build --release` first (see README.md). Needs s8-lean.exe and s8-gen.exe
in .\target\release\ (or pass -Bin).

Modes (what "cold" can feasibly mean on one PC, strongest first):

  AfterReboot  The real thing. Reboot, log in, leave the desktop alone for 2 minutes, run this once
               with exactly ONE -Entries value (required). Repeat for 5 reboots (and 5 more for the
               other size if you want both). Each run adds one line to
               results\windows-afterreboot.jsonl. One start per boot: the boot time is written to
               results\afterreboot-boots.txt before the start, and a second run in the same boot is
               refused. The folder must exist already (made by a Warm run): this mode neither
               generates nor lists it, since either would warm the cache.
  Flushed      Cold-ish, no reboot. Before every run, RAMMap (Sysinternals, run as administrator)
               empties the standby list, the modified list and the working sets, so the exe and the
               folder come off the disk again. Needs -RamMap <path to RAMMap64.exe>. Close to cold,
               not the same: drivers, the shell and the font cache stay warm.
  Warm         Back-to-back starts on a quiet machine (the "first frame, warm" target). One extra
               start first, discarded (it pays the antivirus scan of a new exe).

Every mode writes one JSON line per valid start to results\windows-<mode>.jsonl, and prints median
and worst per metric. A start that does not end with status "ok" and exit code 0 (unreadable
folder, entry count other than -Entries, timeout, window closed) goes to
results\windows-<mode>.rejected.jsonl and is left out of the summary. The start time in the app is
Windows' own process creation time (GetProcessTimes), so launcher overhead is not in it.

Examples:
  .\run-windows.ps1 -Mode Warm
  .\run-windows.ps1 -Mode Flushed -RamMap C:\Tools\RAMMap64.exe
  .\run-windows.ps1 -Mode AfterReboot -Entries 1000      # after each reboot, 5 times
#>
param(
    [ValidateSet('Warm', 'Flushed', 'AfterReboot')][string]$Mode = 'Warm',
    [int]$Runs = 5,
    [int[]]$Entries = @(),
    [string]$Data = (Join-Path $PSScriptRoot 'data'),
    [string]$Bin = (Join-Path $PSScriptRoot 'target\release'),
    [string]$RamMap = ''
)
$ErrorActionPreference = 'Stop'
$exe = Join-Path $Bin 's8-lean.exe'
$gen = Join-Path $Bin 's8-gen.exe'
$resDir = Join-Path $PSScriptRoot 'results'
New-Item -ItemType Directory -Force $resDir, $Data | Out-Null
$out = Join-Path $resDir ("windows-" + $Mode.ToLower() + ".jsonl")
$rejected = Join-Path $resDir ("windows-" + $Mode.ToLower() + ".rejected.jsonl")

if ($Mode -eq 'AfterReboot') {
    if ($Entries.Count -ne 1) { throw '-Mode AfterReboot needs exactly one -Entries value, e.g. -Entries 1000' }
} elseif ($Entries.Count -eq 0) {
    $Entries = @(1000, 100000)
}

foreach ($f in $exe, $gen) { if (-not (Test-Path $f)) { throw "Missing $f. Run: cargo build --release" } }
if ($Mode -eq 'Flushed' -and -not (Test-Path $RamMap)) { throw '-Mode Flushed needs -RamMap <path to RAMMap64.exe>' }
if ($Mode -eq 'Flushed') {
    $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole('Administrator')
    if (-not $admin) { throw 'RAMMap needs an administrator PowerShell for -Mode Flushed' }
}

$boot = (Get-CimInstance Win32_OperatingSystem).LastBootUpTime
$upMin = [math]::Round(((Get-Date) - $boot).TotalMinutes, 1)
$bootKey = $boot.ToUniversalTime().ToString('o')

if ($Mode -eq 'AfterReboot') {
    # Before anything touches the folder or the exe: one start per boot.
    $boots = Join-Path $resDir 'afterreboot-boots.txt'
    if ((Test-Path $boots) -and ((Get-Content $boots) -contains $bootKey)) {
        throw "Already ran after this boot ($bootKey). Reboot first: a second start is warm."
    }
    if ($upMin -gt 30) { Write-Warning "Up for $upMin min: this is not a cold start after boot. Reboot first." }
    $d = Join-Path $Data "e$($Entries[0])"
    # Test-Path reads the parent folder only, not the folder's entries.
    if (-not (Test-Path $d)) { throw "Missing $d. Run -Mode Warm once first (it generates the folders)." }
    Add-Content -Path $boots -Value $bootKey
} else {
    # Generate the folders once (a few minutes for 100,000 entries; antivirus slows file creation).
    # s8-gen builds in e<n>.partial and renames it only when complete; an existing folder is counted.
    foreach ($n in $Entries) {
        $d = Join-Path $Data "e$n"
        if (-not (Test-Path $d)) {
            & $gen $d $n | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "s8-gen failed for $n entries (exit code $LASTEXITCODE)" }
        }
        $got = @(Get-ChildItem -LiteralPath $d -Force).Count
        if ($got -ne $n) { throw "$d has $got entries, expected $n. Delete it and run again." }
    }
}

function Invoke-One([string]$dir, [int]$n, [int]$i, [string]$extra) {
    $o = [IO.Path]::GetTempFileName()
    $label = "windows mode=$Mode entries=$n run=$i uptime_min=$upMin boot=$bootKey $extra"
    $p = Start-Process -FilePath $exe -ArgumentList @('--dir', "`"$dir`"", '--expect', "$n", '--label', "`"$label`"") `
        -RedirectStandardOutput $o -PassThru -Wait
    # The app's JSON line; anything else (a warning on stderr merged in by a wrapper) is skipped.
    $line = "$(@(Get-Content $o | Where-Object { $_.StartsWith('{') }) | Select-Object -Last 1)".Trim()
    Remove-Item $o -Force
    if (-not $line.StartsWith('{')) { Write-Warning "run $i ($n): no JSON, exit code $($p.ExitCode). Rejected."; return $null }
    $r = $line | ConvertFrom-Json
    if ($p.ExitCode -ne 0 -or $r.status -ne 'ok' -or $r.read_entries -ne $n) {
        Write-Warning "run $i ($n): status $($r.status), exit code $($p.ExitCode): $($r.error). Rejected."
        Add-Content -Path $rejected -Value $line
        return $null
    }
    Add-Content -Path $out -Value $line
    return $r
}

$all = @{}
foreach ($n in $Entries) {
    $dir = Join-Path $Data "e$n"
    $all[$n] = @()
    if ($Mode -eq 'AfterReboot') {
        $r = Invoke-One $dir $n 1 'cold=reboot'
        if ($r) { $all[$n] += $r }
        continue   # one start per boot
    }
    if ($Mode -eq 'Warm') { Invoke-One $dir $n 0 'discarded=1' | Out-Null }
    for ($i = 1; $i -le $Runs; $i++) {
        if ($Mode -eq 'Flushed') {
            foreach ($sw in '-Ew', '-Es', '-Em', '-Et', '-E0') { & $RamMap $sw | Out-Null; Start-Sleep -Milliseconds 300 }
            Start-Sleep -Seconds 2
        }
        $r = Invoke-One $dir $n $i "cold=$($Mode -eq 'Flushed')"
        if ($r) { $all[$n] += $r }
    }
}

function Med($v) { $s = @($v | Sort-Object); if ($s.Count -eq 0) { return $null }; $s[[int][math]::Floor(($s.Count - 1) / 2)] }
function Show($name, $v, $unit) {
    $v = @($v | Where-Object { $_ -ne $null })
    if ($v.Count -eq 0) { return }
    $w = ($v | Measure-Object -Maximum).Maximum
    '  {0,-28} median {1,9:N1}  worst {2,9:N1} {3}  (n={4})' -f $name, (Med $v), $w, $unit, $v.Count
}
foreach ($n in $Entries) {
    $rs = $all[$n]
    if ($rs.Count -eq 0) { continue }
    "entries=$n  mode=$Mode"
    Show 'process start -> main' ($rs | % { $_.marks_ms.main }) 'ms'
    Show 'first frame presented' ($rs | % { $_.marks_ms.first_present }) 'ms'
    Show 'list shown' ($rs | % { $_.marks_ms.list_present }) 'ms'
    Show 'list after first frame' ($rs | % { $_.list_after_first_ms }) 'ms'
    $within = @($rs | ? { $_.list_within_refresh }).Count
    '  {0,-28} {1} of {2} runs (target: list within 16.7 ms of the first frame)' -f 'list within one refresh', $within, $rs.Count
    Show 'list frames after first' ($rs | % { $_.frames.list_frames_after_first }) 'frames'
    Show 'read (worker)' ($rs | % { $_.list_ms.read }) 'ms'
    Show 'worker -> UI message' ($rs | % { $_.list_ms.deliver }) 'ms'
    Show 'set_entries' ($rs | % { $_.list_ms.set_entries }) 'ms'
    Show 'private bytes at 3 s' ($rs | % { $_.mem.private_bytes / 1MB }) 'MiB'
    Show 'working set at 3 s' ($rs | % { $_.mem.working_set_bytes / 1MB }) 'MiB'
    Show 'private 1 s after list' ($rs | % { $_.mem_after_list.private_bytes / 1MB }) 'MiB'
    Show 'scroll file-row share' ($rs | % { 100 * $_.scroll.file_row_share }) '%'
    Show 'scroll cost p95' ($rs | % { $_.scroll.cost_ms.p95 }) 'ms'
    Show 'scroll cost p99' ($rs | % { $_.scroll.cost_ms.p99 }) 'ms'
    Show 'scroll cost max' ($rs | % { $_.scroll.cost_ms.max }) 'ms'
    $pct = $rs | % { 100 * $_.scroll.frac_cost_le_8ms }
    '  {0,-28} lowest {1,9:N1} %' -f 'frames <= 8 ms', ($pct | Measure-Object -Minimum).Minimum
    '  exe size: {0:N2} MiB' -f ($rs[0].exe_bytes / 1MB)
}
"raw lines: $out"
if (Test-Path $rejected) { "rejected lines: $rejected" }
