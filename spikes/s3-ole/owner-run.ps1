[CmdletBinding()]
param([switch]$DryRun, [string[]]$Only)

function New-S3Verdict($Condition, $Status, $Reason) {
    [pscustomobject]@{ Condition = $Condition; Verdict = $Status; Reason = $Reason }
}

function Get-S3RowEvidence([string]$Log) {
    $seen = [Collections.Generic.HashSet[int]]::new()
    $painted = [Collections.Generic.HashSet[int]]::new()
    $row = $null
    $delivered = $false
    foreach ($line in ($Log -split '\r?\n')) {
        if ($line -match '^\s*[\d.]+s\s+OLE (DragEnter|DragOver).*; row (\d+):') {
            $row = [int]$Matches[2]
            $null = $seen.Add($row)
            $delivered = $false
        } elseif ($line -match '^\s*[\d.]+s\s+OLE (DragEnter|DragOver|DragLeave|Drop)\b') {
            $row = $null
        } elseif ($line -match '^\s*[\d.]+s\s+Proxy highlight: row (\d+):') {
            $delivered = $null -ne $row -and $row -eq [int]$Matches[1]
        } elseif ($line -match '^\s*[\d.]+s\s+fresh frame \d+ presented .*; row (\d+):') {
            if ($delivered -and $row -eq [int]$Matches[1]) {
                $null = $painted.Add($row)
            }
        }
    }
    [pscustomobject]@{ Seen = $seen.Count; Painted = $painted.Count }
}

function Get-S3Verdicts([string]$Log, [bool]$Patched, [bool]$NoTicks) {
    $chunks = $Log -split '(?m)(?=^[ \t]*[\d.]+s[ \t]+drag out \((?:Deferred|Inline)\): )'
    $own = @($chunks | Where-Object {
        $_ -match '^[ \t]*[\d.]+s[ \t]+drag out \((?:Deferred|Inline)\): charlie\.txt \+ delta\.txt' -and
        $_ -match 'DoDragDrop returned: Ok\('
    })
    $attempt = if ($own.Count) { $own[-1] } else { '' }
    $wrapped = [regex]::Match($attempt, '(?s)DoDragDrop begin.*?(?=DoDragDrop returned:)').Value
    $stationary = [regex]::Match($wrapped, 'stationary over row \d+: (\d+) ms, (\d+) fresh frames, (\d+) live Proxy ticks, (\d+)/(\d+) intervals painted')
    $counts = [regex]::Match($attempt, '(\d+) ms in DoDragDrop; fresh frames presented: (\d+); live Proxy ticks: (\d+)')
    $ownRows = Get-S3RowEvidence $wrapped
    $incoming = Get-S3RowEvidence $chunks[0]
    $incomingDrop = $chunks[0] -match 'DROP of 2 [^\r\n]*[\\/]in-echo\.txt[^\r\n]*[\\/]in-foxtrot\.txt|DROP of 2 [^\r\n]*[\\/]in-foxtrot\.txt[^\r\n]*[\\/]in-echo\.txt'
    $ticks = [regex]::Matches($wrapped, 'drag sample \(\d+ ms\): \d+ fresh frames, [1-9]\d* live Proxy ticks').Count

    if ($NoTicks) {
        New-S3Verdict 1 inconclusive 'Worker ticks are disabled in this launch.'
        New-S3Verdict 2 inconclusive 'Worker ticks are disabled in this launch.'
    } else {
        if (!$stationary.Success) {
            New-S3Verdict 1 inconclusive 'No recorded four-second stationary interval over a spike row.'
        } elseif ($ownRows.Seen -lt 2) {
            New-S3Verdict 1 inconclusive 'The stationary interval was logged, but fewer than two rows were hovered.'
        } elseif ($ownRows.Painted -lt 2 -or [int]$stationary.Groups[2].Value -eq 0 -or
            [int]$stationary.Groups[4].Value -lt ([int]$stationary.Groups[5].Value - 1)) {
            New-S3Verdict 1 fail 'Fresh frames did not keep up during row changes and the stationary interval.'
        } else {
            New-S3Verdict 1 pass "Frames followed row changes. $($stationary.Groups[4].Value)/$($stationary.Groups[5].Value) stationary samples painted."
        }
        if (!$counts.Success -or [int]$counts.Groups[1].Value -lt 4000) {
            New-S3Verdict 2 inconclusive 'No completed charlie/delta drag lasted at least four seconds.'
        } elseif ($ticks -lt 2 -or ($stationary.Success -and [int]$stationary.Groups[3].Value -eq 0)) {
            New-S3Verdict 2 fail 'The log lacks sustained Proxy ticks during DoDragDrop.'
        } else {
            New-S3Verdict 2 pass "$ticks separate in-drag samples saw new Proxy ticks."
        }
    }

    if ($ownRows.Seen -lt 2 -or !$incomingDrop -or $incoming.Seen -lt 2) {
        New-S3Verdict 3 inconclusive 'Need both incoming fixtures dropped and at least two hovered rows in each direction.'
    } elseif ($ownRows.Painted -lt 2 -or $incoming.Painted -lt 2) {
        New-S3Verdict 3 fail 'At least two hovered rows in each direction did not reach a matching Proxy update and fresh frame.'
    } else {
        New-S3Verdict 3 pass 'Incoming and outgoing row highlights reached fresh frames through Proxy.'
    }

    if (!$Patched -or $Log -notmatch 'mode Deferred, toolkit patched,') {
        New-S3Verdict 4 inconclusive 'Requires the patched deferred build.'
    } elseif ($ownRows.Seen -lt 2) {
        New-S3Verdict 4 inconclusive 'Need at least two hovered rows in a patched outbound drag.'
    } elseif ($ownRows.Painted -lt 2) {
        New-S3Verdict 4 fail 'The patched host did not present both row changes during DoDragDrop.'
    } else {
        New-S3Verdict 4 pass 'The patched host presented row changes during DoDragDrop with frame_please compiled out.'
    }

    $frame = [regex]::Match($attempt, 'drag queue requested damage for frame (\d+)').Groups[1].Value
    $beforeReturn = ($attempt -split 'DoDragDrop returned:', 2)[0]
    if (!$NoTicks -or !$Patched) {
        New-S3Verdict 5 inconclusive 'Requires the patched launch with --no-ticks.'
    } elseif (!$frame -or !$counts.Success -or $Log -notmatch 'toolkit patched, worker ticks off') {
        New-S3Verdict 5 inconclusive 'Need a completed patched no-ticks drag with a queued frame.'
    } elseif ($beforeReturn -notmatch "host requested redraw while modal work queued: frame $frame(?!\d)") {
        if ($beforeReturn -match "host skipped queued redraw, paint already requested: frame $frame(?!\d)") {
            New-S3Verdict 5 inconclusive 'A paint was already queued. Retry after the press repaints.'
        } else {
            New-S3Verdict 5 fail "The host did not log a queued redraw request for frame $frame."
        }
    } elseif ($beforeReturn -notmatch "queued drag damage presented at frame $frame(?!\d)" -or
        [int]$counts.Groups[3].Value -ne 0) {
        New-S3Verdict 5 fail "Frame $frame was not presented before the return, or worker ticks arrived."
    } elseif ($ownRows.Seen -lt 2) {
        New-S3Verdict 5 inconclusive 'The queued redraw and zero ticks are logged. Move over at least two rows.'
    } elseif ($ownRows.Painted -lt 2) {
        New-S3Verdict 5 fail 'Queued redraw occurred, but row highlights did not follow the pointer.'
    } else {
        New-S3Verdict 5 pass "Host-requested frame $frame and row changes appeared with zero worker ticks."
    }
}

function Get-S3Directory([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction Stop
    if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Unsafe fixture directory: $Path"
    }
    $item
}

function Get-S3RunRoot([string]$Path, [int]$ProcessId) {
    $temp = [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetFullPath([IO.Path]::GetTempPath()))
    if (![IO.Path]::IsPathFullyQualified($Path) -or [IO.Path]::GetFullPath($Path) -cne $Path -or
        [IO.Path]::GetDirectoryName($Path) -ine $temp -or [IO.Path]::GetFileName($Path) -notmatch "^s3-ole-$ProcessId-\d+$") {
        throw "Invalid recorded S3 path for process $ProcessId ($Path)."
    }
    $root = Get-S3Directory $Path
    for ($dir = $root.Parent; $null -ne $dir; $dir = $dir.Parent) {
        $null = Get-S3Directory $dir.FullName
    }
    $root.FullName
}

function Test-S3Fixture([IO.FileSystemInfo]$File) {
    if ($File -isnot [IO.FileInfo] -or ($File.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return $false }
    $expected = "spike S3 test file $($File.Name)" + [char]10
    $File.Length -eq $expected.Length -and [IO.File]::ReadAllText($File.FullName) -ceq $expected
}

function Assert-S3DryRun([string]$Root, [string]$Log, $Variant, [string[]]$Outgoing, [string[]]$Incoming) {
    foreach ($marker in @('outgoing effects: Copy only',
        'RegisterDragDrop (spike target): 0x00000000',
        'window shown: Win32 visible=true, first present OK, focused=false',
        'closing window (smoke timer)', 'RevokeDragDrop (spike target): 0x00000000',
        'S3 event loop exited')) {
        if (!$Log.Contains($marker)) { throw "Missing startup evidence: $marker" }
    }
    $ole = if ($Variant.Patched) { 'OleInitialize: 0x00000000' } else { 'OleInitialize: 0x00000001' }
    if (!$Log.Contains($ole) -or !$Log.Contains("mode $($Variant.Mode), toolkit $($Variant.Toolkit), worker ticks $($Variant.Ticks)")) {
        throw 'Logged OLE status or execution mode differs from the requested launch.'
    }
    if ($Variant.Mode -eq 'Deferred' -and !$Log.Contains('smoke: deferred result delivered by Proxy')) {
        throw 'The deferred startup probe did not return.'
    }
    if ($Variant.Patched) {
        $request = $Log.IndexOf('host requested redraw while modal work queued: frame ')
        $ran = $Log.IndexOf('smoke: deferred closure ran')
        if ($request -lt 0 -or $request -ge $ran) { throw 'Missing host queued-redraw startup trace.' }
    }
    foreach ($spec in @(
        @{ Dir = 'incoming'; Names = $Incoming; Log = 'Explorer drag-in directory' }
        @{ Dir = 'source'; Names = $Outgoing; Log = 'test source directory' }
        @{ Dir = 'destination'; Names = @(); Log = 'Explorer destination directory' }
    )) {
        $path = Join-Path $Root $spec.Dir
        $dir = Get-S3Directory $path
        if (!$Log.Contains("$($spec.Log): $path")) { throw "Missing logged fixture path: $path" }
        $entries = @($dir.GetFileSystemInfos())
        if ($entries.Count -ne $spec.Names.Count) { throw "Unexpected fixture count in $path" }
        foreach ($entry in $entries) {
            if ($entry.Name -cnotin $spec.Names -or !(Test-S3Fixture $entry)) {
                throw "Unexpected fixture: $($entry.FullName)"
            }
        }
    }
}

function Invoke-S3Variant($Variant, [string]$Repo, [bool]$Smoke) {
    $info = [Diagnostics.ProcessStartInfo]::new((Join-Path $Repo $Variant.Exe))
    $info.WorkingDirectory = $Repo
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    foreach ($arg in $Variant.Args) { $info.ArgumentList.Add($arg) }
    if ($Variant.Patched) { $info.Environment['MDSHARED_MODAL_TRACE'] = '1' }
    if ($Smoke) {
        $info.ArgumentList.Add('--seconds')
        $info.ArgumentList.Add('2')
    }

    $name = "s3-owner-$($Variant.Name)-$(Get-Date -Format yyyyMMdd-HHmmss-fffffff)-$PID.log"
    $logPath = Join-Path ([IO.Path]::GetTempPath()) $name
    $info.Environment['MDFILE_S3_RUN_LOG'] = $name
    $writer = [IO.StreamWriter]::new([IO.File]::Open($logPath, [IO.FileMode]::CreateNew))
    try {
        $writer.WriteLine("S3 runner PID $PID launching $($Variant.Name)")
    } finally {
        $writer.Dispose()
    }
    $process = $null
    $reader = $null
    $lines = [Collections.Generic.List[string]]::new()
    $failure = $null
    try {
        $reader = [IO.StreamReader]::new([IO.File]::Open(
            $logPath, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite
        ), [Text.Encoding]::UTF8)
        $process = [Diagnostics.Process]::Start($info)
        Write-Host ""
        Write-Host "=== $($Variant.Name) ==="
        if ($Smoke) {
            Write-Host 'Dry run. The spike closes itself after two seconds.'
        } else {
            Write-Host '1. In the logged Explorer drag-in folder, select in-echo.txt and in-foxtrot.txt. Drag across at least two spike rows, try Ctrl and Shift, then drop on a row.'
            Write-Host '2. Grab alpha.txt to drag the alpha.txt and bravo.txt pair. Drop only into the Explorer window whose address bar exactly matches the logged destination. Cancel any replace prompt. Confirm alpha.txt and bravo.txt arrive and the originals are intact.'
            Write-Host '3. Grab charlie.txt to drag the charlie.txt and delta.txt pair. Pause a second before moving, cross at least two spike rows, then hold still for six seconds over a row. Drop or press Esc. Close the spike when finished.'
            Write-Host 'If either Explorer window closes early, open File Explorer, paste its printed folder path into the address bar, and press Enter.'
        }
        $clock = [Diagnostics.Stopwatch]::StartNew()
        $partial = ''
        while ($true) {
            $exited = $process.HasExited
            # This is an ordinary file. EOF describes the current length, even after a crash.
            $batch = ($partial + $reader.ReadToEnd()) -split "\n"
            $partial = $batch[-1]
            for ($i = 0; $i -lt $batch.Length - 1; $i++) {
                $line = $batch[$i].TrimEnd([char]13)
                $lines.Add($line)
                if ($line -match '^(Explorer (drag-in|destination) directory:|s3-ole:|NO DROP TARGET|S3 panic |S3 caught panic)') {
                    Write-Host $line
                } elseif ($line -match '^\s*[\d.]+s\s+(copy destination (observed|unconfirmed):|after drag: both originals intact=)') {
                    Write-Host $line
                }
            }
            if ($exited) {
                if ($partial) { $lines.Add($partial) }
                break
            }
            if ($Smoke -and $clock.ElapsedMilliseconds -ge 15000) {
                throw 'The smoke window exceeded its 15 second timeout.'
            }
            $null = $process.WaitForExit(100)
        }
        if ($process.ExitCode -ne 0) {
            $failure = "Spike crashed with exit code $($process.ExitCode)."
        }
    } catch {
        $failure = $_.Exception.Message
        if ($process -and !$process.HasExited) {
            if ($Smoke) {
                $process.Kill()
            } else {
                Write-Warning 'Log capture stopped. Close the spike window to continue.'
            }
            $process.WaitForExit()
        }
    } finally {
        $processId = if ($process) { $process.Id } else { 0 }
        if ($reader) { $reader.Dispose() }
        if ($process) { $process.Dispose() }
    }
    if ($failure) {
        [IO.File]::AppendAllText($logPath, [Environment]::NewLine + $failure + [Environment]::NewLine)
    }
    Write-Host "Log saved to $logPath"
    [pscustomobject]@{
        ProcessId = $processId
        LogPath = $logPath
        Log = ($lines -join [Environment]::NewLine)
        Failure = $failure
    }
}

function Invoke-S3Owner([bool]$Smoke, [string[]]$Selected) {
    $repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
    if ((Get-Location).ProviderPath -ine $repo) { throw 'Run this script from the mdfile repository root.' }
    $outgoing = @('alpha.txt','bravo.txt','charlie.txt','delta.txt','echo.txt','foxtrot.txt')
    $incoming = @('in-echo.txt','in-foxtrot.txt')
    $pinned = 'spikes/s3-ole/target/release/s3-ole.exe'
    $patched = 'spikes/s3-ole/patched/target/release/s3-ole.exe'
    $variants = @(
        @{Name='Deferred'; Exe=$pinned; Mode='Deferred'; Toolkit='pinned'; Ticks='on'; Args=@(); Patched=$false; NoTicks=$false}
        @{Name='Inline'; Exe=$pinned; Mode='Inline'; Toolkit='pinned'; Ticks='on'; Args=@('--inline'); Patched=$false; NoTicks=$false}
        @{Name='Patched'; Exe=$patched; Mode='Deferred'; Toolkit='patched'; Ticks='on'; Args=@(); Patched=$true; NoTicks=$false}
        @{Name='Patched-no-ticks'; Exe=$patched; Mode='Deferred'; Toolkit='patched'; Ticks='off'; Args=@('--no-ticks'); Patched=$true; NoTicks=$true}
    )
    if ($null -ne $Selected) {
        # Support both a PowerShell array and comma-separated names from pwsh -File.
        $names = @($Selected | ForEach-Object { ($_ -split ',').Trim() })
        $unknown = @($names | Where-Object { $_ -notin $variants.Name })
        if (!$names.Count -or $unknown.Count) {
            throw "Expected -Only names from $($variants.Name -join ', '). Unknown names: $($unknown -join ', ')."
        }
        $variants = @($variants | Where-Object { $_.Name -in $names })
    }
    foreach ($exe in ($variants.Exe | Select-Object -Unique)) {
        if (!(Test-Path -LiteralPath (Join-Path $repo $exe) -PathType Leaf)) {
            throw "Missing $exe. Build both releases using spikes/s3-ole/README.md first."
        }
    }
    $roots = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $summary = [Collections.Generic.List[object]]::new()
    $folders = [Collections.Generic.List[string]]::new()
    $folderNote = 'These fixture folders were left in the temp directory. You can delete them by hand.'
    $failed = $false
    foreach ($variant in $variants) {
        $run = Invoke-S3Variant $variant $repo $Smoke
        $root = $null
        $failure = $run.Failure
        $paths = @()
        try {
            $record = [regex]::Matches($run.Log, '(?m)^S3 run directory: ([^\r\n]+)\r?$')
            if ($record.Count -eq 1) {
                $root = Get-S3RunRoot $record[0].Groups[1].Value $run.ProcessId
                if (!$roots.Add($root)) { throw "The spike reused an earlier fixture: $root" }
                $paths += $root
                foreach ($name in @('incoming', 'source', 'destination')) {
                    $path = Join-Path $root $name
                    if (Test-Path -LiteralPath $path -PathType Container) { $paths += $path }
                }
            } elseif (!$failure -or $record.Count -gt 1) {
                throw 'Expected one directory recorded at creation.'
            }
            if ($Smoke -and !$failure) {
                Assert-S3DryRun $root $run.Log $variant $outgoing $incoming
                Write-Host 'Smoke checks passed. Found two incoming files, six source files and an empty destination.'
            } elseif (!$failure -and $run.Log -match 'DoDragDrop returned: Ok\("dropped [^\r\n]*effect Copy') {
                $destination = Get-S3Directory (Join-Path $root 'destination')
                $found = @($destination.GetFileSystemInfos() | Where-Object {
                    $_.Name -cin @('alpha.txt', 'bravo.txt') -and (Test-S3Fixture $_)
                })
                if ($found.Count -eq 2) {
                    $observed = "Matching alpha/bravo copies observed at close in $($destination.FullName)"
                    [IO.File]::AppendAllText($run.LogPath, $observed + [Environment]::NewLine)
                    Write-Host $observed
                }
            }
        } catch {
            $failure = (@($failure, $_.Exception.Message) | Where-Object { $_ }) -join ' '
        }
        $folderReport = @("$($variant.Name) fixture folders:") + @(if ($paths.Count) { $paths } else { '(none recorded)' })
        $folders.AddRange([string[]]$folderReport)
        [IO.File]::AppendAllLines($run.LogPath, [string[]](@($folderNote) + $folderReport))
        if ($failure) {
            $failed = $true
            Write-Warning $failure
            $verdicts = foreach ($n in 1..5) { New-S3Verdict $n inconclusive $failure }
        } elseif ($Smoke) {
            $verdicts = foreach ($n in 1..5) { New-S3Verdict $n inconclusive 'Dry run. Drag evidence was deliberately not collected.' }
        } else {
            $verdicts = Get-S3Verdicts $run.Log $variant.Patched $variant.NoTicks
        }
        $verdicts | Format-Table -Wrap -AutoSize | Out-Host
        $summary.Add([pscustomobject]@{
            Run = $variant.Name
            Frames = $verdicts[0].Verdict
            Proxy = $verdicts[1].Verdict
            Highlights = $verdicts[2].Verdict
            Host = $verdicts[3].Verdict
            'No ticks' = $verdicts[4].Verdict
        })
    }
    Write-Host '=== S3 summary ==='
    $summary | Format-Table -AutoSize | Out-Host
    Write-Host $folderNote
    foreach ($line in $folders) { Write-Host $line }
    if ($failed) { throw 'At least one S3 launch or fixture check failed. See the per-run messages.' }
}

if ($MyInvocation.InvocationName -ne '.') {
    $ErrorActionPreference = 'Stop'
    $runnerLock = [Threading.Mutex]::new($false, 'Local\mdfile-s3-owner')
    $owned = $false
    try {
        try { $owned = $runnerLock.WaitOne(0) }
        catch [Threading.AbandonedMutexException] { $owned = $true }
        if (!$owned) { throw 'An S3 owner runner is already running.' }
        $spikeLock = $null
        if ([Threading.Mutex]::TryOpenExisting('Local\mdfile-s3-spike', [ref]$spikeLock)) {
            $spikeLock.Dispose()
            throw 'An S3 spike is already running. Close it before starting another runner.'
        }
        Invoke-S3Owner ([bool]$DryRun) $Only
    } finally {
        if ($owned) { $runnerLock.ReleaseMutex() }
        $runnerLock.Dispose()
    }
}
