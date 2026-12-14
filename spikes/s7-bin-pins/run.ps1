param(
    [Parameter(Mandatory)][ValidateSet('Settings','Smoke','Matrix','Pins')][string]$Mode,
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$Before,
    [Parameter(Mandatory)][string]$Log,
    [switch]$DisposableProfile
)

. "$PSScriptRoot\shell-read.ps1"
. "$PSScriptRoot\pin-control.ps1"
if ($Mode -ne 'Settings' -and !$DisposableProfile) {
    throw 'A future mutation run requires exclusive use of a disposable Windows profile'
}
$Exe = (Resolve-Path -LiteralPath $Exe).Path
$shell = New-Object -ComObject Shell.Application
$tempRoot = [IO.Path]::GetFullPath((Join-Path $env:TEMP 's7-spike'))
$secondRoot = 'D:\s7-spike'
$owned = [Collections.Generic.List[string]]::new()
$fileHashes = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::Ordinal)
$activeOperations = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
$validatedReceipts = [Collections.Generic.List[object]]::new()
$pinUncertain = $false
$stamp = [datetime]::new(2025,2,3,4,5,6,[DateTimeKind]::Utc)

function Write-S7($Entry) {
    $line = $Entry | ConvertTo-Json -Depth 7 -Compress
    Add-Content -LiteralPath $Log -Value $line -Encoding utf8
    Write-Output $line
}

function Invoke-Helper([string[]]$Arguments) {
    $lines = @(& $Exe @Arguments 2>&1 | ForEach-Object { "$_" })
    [pscustomobject]@{ Code = $LASTEXITCODE; Text = $lines -join ' | '; Lines = $lines }
}

function Get-S7Settings([string]$DriveRoot) {
    $drive = [IO.DriveInfo]::new($DriveRoot)
    $key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume'
    $id = @((& mountvol.exe $DriveRoot /L | Select-String '\{[^}]+\}').Matches.Value)
    if ($id.Count -ne 1) { throw "Could not resolve volume GUID for $DriveRoot" }
    $registry = Get-ItemProperty -LiteralPath (Join-Path $key $id[0]) -ErrorAction Stop
    $probe = Invoke-Helper @('probe', (Join-Path $DriveRoot 's7-spike\s7-test-probe'))
    $capacity = [int64]$registry.MaxCapacity * 1MB
    [pscustomobject]@{
        Drive = $DriveRoot; Format = $drive.DriveFormat; MaxMiB = $registry.MaxCapacity
        Nuke = $registry.NukeOnDelete; Free = $drive.AvailableFreeSpace; Capacity = $capacity
        Probe = $probe
    }
}

function Protect-S7Bin([string]$DriveRoot) {
    $settings = Get-S7Settings $DriveRoot
    if ($settings.Format -ne 'NTFS' -or $settings.Nuke -ne 0 -or $settings.Free -lt 1GB -or
        $settings.Probe.Code -ne 0 -or $settings.Probe.Text -notmatch 'held=(\d+) room=(\d+)') {
        throw "Could not establish safe Recycle Bin settings for $DriveRoot"
    }
    $held = [int64]$Matches[1]
    $room = [int64]$Matches[2]
    if ($room -lt 1GB -or $settings.Capacity - $held -ne $room) {
        throw "Could not establish safe Recycle Bin quota headroom for $DriveRoot"
    }
}

function New-S7Dir([string]$Path) {
    if ([IO.Path]::Exists($Path)) { throw "Fixture already exists: $Path" }
    # CreateNew analogue for a directory, without -Force or adopting an existing folder.
    New-Item -ItemType Directory -Path $Path -ErrorAction Stop | Out-Null
    $owned.Add($Path)
}

function New-S7File([string]$Path, [string]$Content, [int]$LargeMiB = 0) {
    $stream = [IO.FileStream]::new($Path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
    $owned.Add($Path)
    try {
        if ($LargeMiB) {
            $buffer = [byte[]]::new(1MB)
            $random = [Random]::new(7)
            for ($index = 0; $index -lt $LargeMiB; $index++) {
                $random.NextBytes($buffer)
                $stream.Write($buffer, 0, $buffer.Length)
            }
        } else {
            $buffer = [Text.Encoding]::UTF8.GetBytes($Content)
            $stream.Write($buffer, 0, $buffer.Length)
        }
    } finally { $stream.Dispose() }
    $fileHashes.Add($Path, (Get-S7ItemState $Path).Hash)
}

function Set-S7Times([string]$Path) {
    if ([IO.Directory]::Exists($Path)) {
        [IO.Directory]::SetCreationTimeUtc($Path, $stamp)
        [IO.Directory]::SetLastWriteTimeUtc($Path, $stamp.AddMinutes(1))
        [IO.Directory]::SetLastAccessTimeUtc($Path, $stamp.AddMinutes(2))
    } else {
        [IO.File]::SetCreationTimeUtc($Path, $stamp)
        [IO.File]::SetLastWriteTimeUtc($Path, $stamp.AddMinutes(1))
        [IO.File]::SetLastAccessTimeUtc($Path, $stamp.AddMinutes(2))
    }
}

function Get-S7ItemState([string]$Path, [switch]$SkipHash) {
    $attrs = [IO.File]::GetAttributes($Path)
    if ($attrs.HasFlag([IO.FileAttributes]::ReparsePoint)) { throw 'Unexpected fixture reparse point' }
    $isDir = $attrs.HasFlag([IO.FileAttributes]::Directory)
    $state = [pscustomobject]@{
        Attributes = [int]$attrs; Hash = $null
        Creation = [IO.File]::GetCreationTimeUtc($Path).Ticks
        LastWrite = [IO.File]::GetLastWriteTimeUtc($Path).Ticks
        LastAccess = [IO.File]::GetLastAccessTimeUtc($Path).Ticks
        Bytes = if ($isDir) { 0 } else { [IO.FileInfo]::new($Path).Length }
    }
    if (!$isDir -and !$SkipHash) {
        $stream = [IO.File]::OpenRead($Path)
        try { $state.Hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($stream)) }
        finally { $stream.Dispose() }
    }
    $state
}

function Get-S7ReturnedPair($Call, [string]$Bin, [string[]]$BeforeNames, [string]$Original, [string[]]$Parts) {
    $lines = @($Call.Lines | Where-Object { $_.StartsWith("ticket" + [char]9) })
    if ($lines.Count -eq 0) { return }
    if ($Call.Code -ne 0 -or $lines.Count -ne 1 -or $Call.Text -match 'aborted=true|ticket_error:') {
        throw 'Ambiguous deletion receipt'
    }
    $fields = $lines[0].Split([char]9)
    if ($fields.Count -ne 4 -or $fields[2] -notmatch '^\$R[A-Z0-9]{6}(\.txt)?$' -or
        $fields[1] -ine ('$I' + $fields[2].Substring(2)) -or
        $fields[1] -in $BeforeNames -or $fields[2] -in $BeforeNames) {
        throw 'Unexpected or pre-existing deletion receipt names'
    }
    $data = ConvertFrom-S7Record ([Convert]::FromHexString($fields[3]))
    if ($data.Original -cne $Original -and $data.Original -cne ('\\?\' + $Original)) {
        throw 'Deletion receipt original path does not match the fixture'
    }
    [pscustomobject]@{
        Original = $Original; RecordName = $fields[1]; PayloadName = $fields[2]
        RecordPath = Join-Path $Bin $fields[1]; Payload = Join-Path $Bin $fields[2]
        RecordHex = $data.Hex; Data = $data; Parts = $Parts
    }
}

function Get-S7ShellRecord([string]$Payload) {
    $folder = Get-S7Namespace $shell 10
    foreach ($item in $folder.Items()) {
        if ([string]::Equals($item.Path, $Payload, [StringComparison]::OrdinalIgnoreCase)) { return $item }
    }
}

function Get-S7ShellFields($Item, [string]$Original, $Record) {
    if ($null -eq $Item) { return $null }
    $from = $Item.ExtendedProperty('System.Recycle.DeletedFrom')
    $date = $Item.ExtendedProperty('System.Recycle.DateDeleted')
    $size = $Item.ExtendedProperty('System.Size')
    $secondsFromRecord = if ($date -is [datetime]) {
        # Shell Automation supplies the unzoned DATE in UTC on this host.
        [math]::Round(([datetime]::SpecifyKind($date, [DateTimeKind]::Utc) - $Record.Date).TotalSeconds, 3)
    }
    [pscustomobject]@{
        OriginalParentMatch = $from -eq [IO.Path]::GetDirectoryName($Original)
        OriginalParentExtended = $from -eq ('\\?\' + [IO.Path]::GetDirectoryName($Original))
        Date = if ($date -is [datetime]) { $date.ToString('o') } else { $null }
        SecondsFromRecord = $secondsFromRecord
        Size = $size
        SizeColumn = (Get-S7Namespace $shell 10).GetDetailsOf($Item, 3)
    }
}

function Remove-S7TestItem([string]$Path) {
    if (!$owned.Contains($Path)) { throw 'Refusing to remove an unregistered fixture' }
    if (![IO.Path]::Exists($Path)) { return }
    foreach ($part in [IO.DirectoryInfo]::new($Path).FullName, $Path) {
        if (!($part -eq $tempRoot -or $part -eq $secondRoot -or
            $part.StartsWith("$tempRoot\", [StringComparison]::Ordinal) -or
            $part.StartsWith("$secondRoot\", [StringComparison]::Ordinal))) {
            throw 'Fixture path resolved outside the test roots'
        }
    }
    Assert-S7PlainPath $Path
    $attrs = [IO.File]::GetAttributes($Path)
    if ($attrs.HasFlag([IO.FileAttributes]::ReparsePoint)) { throw 'Refusing to delete a fixture reparse point' }
    if ($attrs.HasFlag([IO.FileAttributes]::Directory)) {
        [IO.Directory]::Delete($Path)
    } else {
        if (!$fileHashes.ContainsKey($Path) -or (Get-S7ItemState $Path).Hash -cne $fileHashes[$Path]) {
            throw 'Fixture contents changed before removal'
        }
        if ($attrs.HasFlag([IO.FileAttributes]::ReadOnly)) {
            [IO.File]::SetAttributes($Path, $attrs -band (-bnot [IO.FileAttributes]::ReadOnly))
        }
        [IO.File]::Delete($Path)
    }
}

function Get-S7Identity([string]$Path, $Pair) {
    $arguments = if ($Pair) {
        @('receipt-identity', $Pair.Original, $Path, $Pair.PayloadName, $Pair.RecordHex)
    } else {
        @('identity', $Path)
    }
    $identity = Invoke-Helper $arguments
    if ($identity.Code -ne 0 -or $identity.Text -cnotmatch '^volume=[0-9A-F]{8} id=[0-9A-F]{16} links=\d+$') {
        throw 'Could not bind fixture file identity'
    }
    $identity.Text
}

function Assert-S7Payload($Ticket, [string]$Path) {
    if ($Path -cne $Ticket.Pair.Payload -and $Path -cne $Ticket.Original) {
        throw 'Payload validation requires the exact receipt path or original path'
    }
    $manifest = Get-S7PayloadManifest $Path $Ticket.Pair.Parts
    if ($manifest.Bytes -ne $Ticket.Pair.Data.Bytes -or $manifest.SHA256 -cne $Ticket.Manifest.SHA256) {
        throw 'Payload bytes or tree shape do not match the deletion receipt'
    }
    $pair = if ($Path -ceq $Ticket.Pair.Payload) { $Ticket.Pair }
    if ((Get-S7Identity $Path $pair) -cne $Ticket.IdBefore) {
        throw 'Payload file identity does not match the deletion receipt'
    }
}

function Assert-S7LiveRecord($Pair) {
    Assert-S7PlainPath $Pair.RecordPath
    $record = Read-S7Record $Pair.RecordPath
    if ($record.Hex -cne $Pair.RecordHex) {
        throw 'Live $I does not match the original path, size and FILETIME in the receipt'
    }
}

function Complete-S7Restore($Ticket) {
    $item = Get-S7ShellRecord $Ticket.Pair.Payload
    if ([IO.Path]::Exists($Ticket.Original)) { throw 'Restore destination already exists' }
    if (![IO.Path]::Exists($Ticket.Pair.Payload)) { throw 'The recorded test payload is missing' }
    Assert-S7PlainPath ([IO.Path]::GetDirectoryName($Ticket.Original))
    Assert-S7LiveRecord $Ticket.Pair
    Assert-S7Payload $Ticket $Ticket.Pair.Payload
    if ($null -ne $item) {
        $item.InvokeVerb('undelete')
        for ($wait = 0; $wait -lt 40 -and ![IO.Path]::Exists($Ticket.Original); $wait++) {
            Start-Sleep -Milliseconds 100
        }
        $method = 'shell undelete'
    } else {
        # No shell call was attempted. Move only this receipt's verified payload.
        if ([IO.Directory]::Exists($Ticket.Pair.Payload)) {
            [IO.Directory]::Move($Ticket.Pair.Payload, $Ticket.Original)
        } else {
            [IO.File]::Move($Ticket.Pair.Payload, $Ticket.Original)
        }
        $method = 'exact payload recovery'
    }
    if (![IO.Path]::Exists($Ticket.Original) -or [IO.Path]::Exists($Ticket.Pair.Payload)) {
        throw 'Restore outcome is uncertain; preserve the receipt and stop'
    }
    # Capture timestamp/attribute evidence before the post-restore hash reads.
    $after = @($Ticket.Paths | ForEach-Object { Get-S7ItemState $_ })
    Assert-S7Payload $Ticket $Ticket.Original
    $orphan = [IO.File]::Exists($Ticket.Pair.RecordPath)
    if ($orphan) {
        Assert-S7LiveRecord $Ticket.Pair
        # Native cleanup rechecks exact bytes and absence of $R on the pinned
        # bin, then disposes the exclusive record handle, never its pathname.
        $cleanup = Invoke-Helper @('remove-orphan', $Ticket.Original, $Ticket.Pair.PayloadName, $Ticket.Pair.RecordHex)
        if ($cleanup.Code -ne 0) { throw 'Verified orphan cleanup failed' }
    }
    [pscustomobject]@{ Method = $method; OrphanRemoved = $orphan; After = $after }
}

function Start-S7Case($Implementation, $Case, $Path, [string[]]$Paths, $HandleMode, $Alias) {
    $parts = @($Paths | ForEach-Object { [IO.Path]::GetRelativePath($Path, $_) })
    $manifest = Get-S7PayloadManifest $Path $parts
    $beforeStates = @($Paths | ForEach-Object { Get-S7ItemState $_ })
    for ($index = 0; $index -lt $Paths.Count; $index++) {
        $entry = $Paths[$index]
        $hash = $beforeStates[$index].Hash
        if (!$owned.Contains($entry) -or ($null -ne $hash -and
            (!$fileHashes.ContainsKey($entry) -or $hash -cne $fileHashes[$entry]))) {
            throw 'Source does not match the created fixture'
        }
    }
    foreach ($entry in ($Paths | Sort-Object Length -Descending)) { Set-S7Times $entry }
    for ($index = 0; $index -lt $Paths.Count; $index++) {
        $stamped = Get-S7ItemState $Paths[$index] -SkipHash
        $stamped.Hash = $beforeStates[$index].Hash
        $beforeStates[$index] = $stamped
    }
    $idBefore = Get-S7Identity $Path
    $bin = Get-S7BinDir ([IO.Path]::GetPathRoot($Path))
    $beforeNames = @(Get-S7RawNames $bin)
    if (!$activeOperations.Add($Path)) { throw 'Fixture deletion already attempted' }
    Write-S7 @{ Kind = 'fixture evidence'; Case = $Case; Original = $Path; Manifest = $manifest; Identity = $idBefore } |
        Write-Information
    $start = [datetime]::UtcNow
    $call = Invoke-Helper @($Implementation, $Path, $HandleMode)
    $end = [datetime]::UtcNow
    $returned = @($call.Lines | Where-Object { $_.StartsWith("ticket" + [char]9) })
    if ($returned.Count) {
        Write-S7 @{ Kind = 'returned receipt'; Case = $Case; Method = $Implementation
            Original = $Path; Lines = $returned; ExitCode = $call.Code } | Write-Information
    }
    $pair = Get-S7ReturnedPair $call $bin $beforeNames $Path $parts
    $present = [IO.Path]::Exists($Path)
    if (!$pair) {
        $reportedBlocked = if ($Implementation -eq 'sprawl') {
            $call.Code -ne 0 -and $call.Text -match 'open source:.*\(os error 32\)'
        } else {
            $call.Text -match 'post_delete=0x80270027 new_item=false' -and $call.Text -match 'aborted=true'
        }
        if (!$present -or $HandleMode -ne 'no-share-delete' -or !$reportedBlocked) {
            throw 'No trusted deletion receipt; preserve evidence and stop'
        }
    }
    if ($pair -and ($present -or $pair.Data.Bytes -ne $manifest.Bytes -or
        $pair.Data.Date -lt $start.AddSeconds(-2) -or $pair.Data.Date -gt $end.AddSeconds(2))) {
        throw 'Deletion receipt size, time or source state does not match'
    }
    $idDuring = if ($Alias) { (Invoke-Helper @('identity', $Alias)).Text }
    $ticket = [pscustomobject]@{
        Implementation = $Implementation; Case = $Case; Original = $Path; Paths = $Paths
        Before = $beforeStates; Manifest = $manifest; Pair = $pair; Item = $null; Present = $present
        Call = $call; Alias = $Alias; IdBefore = $idBefore; IdDuring = $idDuring
    }
    if ($pair) {
        Assert-S7LiveRecord $pair
        Assert-S7Payload $ticket $pair.Payload
        $validatedReceipts.Add($pair)
        Write-S7 @{ Kind = 'validated receipt'; Case = $Case; Pair = $pair; Manifest = $manifest; Identity = $idBefore } |
            Write-Information
        $ticket.Item = Get-S7ShellRecord $pair.Payload
    }
    $ticket
}

function End-S7Case($Ticket) {
    $restore = if ($Ticket.Pair -and !$Ticket.Present) { Complete-S7Restore $Ticket }
    $exists = [IO.Path]::Exists($Ticket.Original)
    $after = if ($restore) { $restore.After } elseif ($exists) { @($Ticket.Paths | ForEach-Object { Get-S7ItemState $_ }) }
    $changes = if ($exists) {
        @(for ($i = 0; $i -lt $Ticket.Paths.Count; $i++) {
            foreach ($property in $Ticket.Before[$i].PSObject.Properties.Name) {
                if ($Ticket.Before[$i].$property -cne $after[$i].$property) { "$i.$property" }
            }
        })
    }
    $idAfter = if ($Ticket.Alias -and $exists) { (Invoke-Helper @('identity', $Ticket.Original)).Text }
    $data = $Ticket.Pair?.Data
    Write-S7 ([ordered]@{
        Kind = 'bin'; Method = $Ticket.Implementation; Case = $Ticket.Case; Drive = [IO.Path]::GetPathRoot($Ticket.Original)
        PathChars = $Ticket.Original.Length; InputBytes = ($Ticket.Before.Bytes | Measure-Object -Sum).Sum
        Call = $Ticket.Call.Text; SourceStayed = $Ticket.Present; SourceAtEnd = $exists
        Record = if ($data) {
            @{ Version = $data.Version; Bytes = $data.Bytes; Date = $data.Date.ToString('o')
               FileTime = $data.FileTime; RecordName = $Ticket.Pair.RecordName; PayloadName = $Ticket.Pair.PayloadName
               OriginalExact = $data.Original -ceq $Ticket.Original
               OriginalExtended = $data.Original -ceq ('\\?\' + $Ticket.Original) }
        }
        Shell = $Ticket.ShellFields
        Restore = if ($restore) { @{ Method = $restore.Method; OrphanRemoved = $restore.OrphanRemoved } }
        Changed = @($changes | Where-Object { $_ })
        Hardlink = if ($Ticket.Alias) {
            @{ SameIdentityDuring = $Ticket.IdBefore -eq $Ticket.IdDuring
               SameIdentityAtEnd = $Ticket.IdBefore -eq $idAfter
               LinkCount = $Ticket.IdBefore -replace '^.*links=', '' }
        }
    })
    if (!$exists -or @($changes | Where-Object { $_ -and $_ -notlike '*.LastAccess' }).Count) {
        throw 'Post-operation fixture state did not match'
    }
    [void]$activeOperations.Remove($Ticket.Original)
}

function New-S7Case($Parent, $Implementation, $Case) {
    $path = Join-Path $Parent "s7-test-$Implementation-$Case.txt"
    $paths = @($path)
    $hold = ''
    $alias = $null
    if ($Case -eq 'long') {
        $nested = $Parent
        while ($nested.Length -lt 295) {
            $nested = Join-Path $nested ('s7-test-' + ('q' * 52))
            New-S7Dir $nested
        }
        $path = Join-Path $nested "s7-test-$Implementation-long.txt"
        $paths = @($path)
    }
    if ($Case -eq 'unicode') {
        $path = Join-Path $Parent "s7-test-$Implementation-İstanbul-雪-🧪.txt"
        $paths = @($path)
    }
    if ($Case -eq 'tree') {
        $path = Join-Path $Parent "s7-test-$Implementation-tree"
        New-S7Dir $path
        $child = Join-Path $path 's7-test-child'
        New-S7Dir $child
        $a = Join-Path $path 's7-test-a.txt'
        $b = Join-Path $child 's7-test-b.txt'
        New-S7File $a 'file a'
        New-S7File $b 'file b, different'
        $paths = @($path, $child, $a, $b)
    } else {
        New-S7File $path "S7 $Case fixture" $(if ($Case -eq 'large') { 200 } else { 0 })
    }
    if ($Case -eq 'readonly') { [IO.File]::SetAttributes($path, ([IO.File]::GetAttributes($path) -bor [IO.FileAttributes]::ReadOnly)) }
    if ($Case -eq 'hardlink') {
        $alias = Join-Path $Parent "s7-test-$Implementation-alias.txt"
        New-Item -ItemType HardLink -Path $alias -Target $path | Out-Null
        $owned.Add($alias)
        $fileHashes.Add($alias, $fileHashes[$path])
    }
    if ($Case -in 'share-delete','no-share-delete') { $hold = $Case }
    $ticket = Start-S7Case $Implementation $Case $path $paths $hold $alias
    $ticket | Add-Member -NotePropertyName ShellFields -NotePropertyValue $(if ($ticket.Pair) {
        Get-S7ShellFields $ticket.Item $ticket.Original $ticket.Pair.Data
    })
    End-S7Case $ticket
}

function Get-S7JumpEvidence([string]$Pin) {
    foreach ($type in 'Automatic','Custom') {
        $ext = if ($type -eq 'Automatic') { 'automaticDestinations-ms' } else { 'customDestinations-ms' }
        $profile = Join-Path $env:APPDATA "Microsoft\Windows\Recent\${type}Destinations\f01b4d95cf55d32a.$ext"
        if (![IO.File]::Exists($profile)) {
            [pscustomobject]@{ Store = $type; Exists = $false }
            continue
        }
        $stream = [IO.File]::Open($profile, 'Open', 'Read', 'ReadWrite,Delete')
        try {
            if ($stream.Length -gt 32MB) { throw 'Quick access destination store exceeds read limit' }
            $bytes = [byte[]]::new($stream.Length)
            $stream.ReadExactly($bytes, 0, $bytes.Length)
        } finally { $stream.Dispose() }
        $contains = $false
        foreach ($offset in 0,1) {
            $text = [Text.Encoding]::Unicode.GetString($bytes, $offset, $bytes.Length - $offset)
            if ($text.Contains($Pin, [StringComparison]::OrdinalIgnoreCase)) { $contains = $true }
        }
        [pscustomobject]@{
            Store = $type; Exists = $true; Length = $bytes.Length; ExactPathBytes = $contains
            SHA256 = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant()
        }
    }
}

function Invoke-S7PinChange([string]$Action, [string]$Fixture) {
    $result = try { Invoke-S7PinWorker $Action $Fixture } catch {
        [pscustomobject]@{ Status = 'failed'; Data = $null }
    }
    $observed = try { Invoke-S7PinWorker 'Snapshot' } catch {
        [pscustomobject]@{ Status = 'failed'; Data = $null }
    }
    $quick = if ($observed.Status -eq 'completed') { @($observed.Data.Quick | Where-Object { $_ -ieq $Fixture }).Count }
    $homeCount = if ($observed.Status -eq 'completed') { @($observed.Data.Home | Where-Object { $_ -ieq $Fixture }).Count }
    Write-S7 @{ Kind = 'pin reconciliation'; Action = $Action; Call = $result.Status
        Observation = $observed.Status; QuickExact = $quick; HomeExact = $homeCount } | Write-Information
    if ($result.Status -ne 'completed' -or $observed.Status -ne 'completed' -or $result.Data.Fixture -cne $Fixture) {
        throw 'Pin action uncertain after reconciliation; preserve the fixture and do not retry'
    }
    $observed.Data
}

if ($Mode -eq 'Settings') {
    foreach ($drive in 'C:\','D:\','E:\','F:\','G:\') { Write-S7 (Get-S7Settings $drive) }
    return
}

$expected = @(Get-Content -LiteralPath $Before -Raw | ConvertFrom-Json)
$current = @(Get-S7Snapshot $shell)
if (($expected | ConvertTo-Json -Depth 5 -Compress) -cne ($current | ConvertTo-Json -Depth 5 -Compress)) {
    throw 'Live bin or actual pin membership differed from the baseline; fixture work did not start'
}

$priorDisposableMarker = [Environment]::GetEnvironmentVariable('S7_DISPOSABLE_PROFILE')
[Environment]::SetEnvironmentVariable('S7_DISPOSABLE_PROFILE', '1')
try {
    if ($Mode -eq 'Pins') {
        New-S7Dir $tempRoot
        # Unpublished nonce in an exclusively used disposable profile.
        $pin = Join-Path $tempRoot ('s7-test-pin-' + [Guid]::NewGuid().ToString('N'))
        New-S7Dir $pin
        $beforePins = Get-S7PinMembership
        if ($pin -iin @($beforePins.Quick) -or $pin -iin @($beforePins.Home)) { throw 'Pin fixture already present' }
        $beforeJump = @(Get-S7JumpEvidence $pin)
        $pinUncertain = $true
        $afterPin = Invoke-S7PinChange 'Pin' $pin
        if (!(Test-S7PinTransition $beforePins $afterPin $pin)) { throw 'The pin change could not be attributed to this run' }
        try {
            Write-S7 @{ Kind = 'pin'; Quick = $true; Home = $true; BeforeStore = $beforeJump
                PinnedStore = @(Get-S7JumpEvidence $pin) }
        } finally {
            $beforeUnpin = Get-S7PinMembership
            if (!(Test-S7PinTransition $beforePins $beforeUnpin $pin)) { throw 'Pin membership changed before unpin' }
            $afterUnpin = Invoke-S7PinChange 'Unpin' $pin
            if (!(Test-S7PinTransition $afterUnpin $beforeUnpin $pin)) { throw 'Pin membership not restored exactly' }
            $pinUncertain = $false
            Write-S7 @{ Kind = 'unpin'; QuickGone = $true; HomeGone = $true; AfterStore = @(Get-S7JumpEvidence $pin) }
        }
    } else {
        Protect-S7Bin ([IO.Path]::GetPathRoot($tempRoot))
        if ($Mode -eq 'Matrix') { Protect-S7Bin 'D:\' }
        New-S7Dir $tempRoot
        $cases = if ($Mode -eq 'Smoke') { @('small') } else {
            @('small','large','readonly','long','unicode','tree','hardlink','share-delete','no-share-delete')
        }
        foreach ($implementation in 'sprawl','shell') {
            $parent = Join-Path $tempRoot "s7-test-$implementation"
            New-S7Dir $parent
            foreach ($case in $cases) {
                New-S7Case $parent $implementation $case
            }
        }
        if ($Mode -eq 'Matrix') {
            New-S7Dir $secondRoot
            foreach ($implementation in 'sprawl','shell') {
                $tickets = @(foreach ($index in 1,2) {
                    $parent = Join-Path $secondRoot "s7-test-$implementation-$index"
                    New-S7Dir $parent
                    $path = Join-Path $parent 's7-test-same.txt'
                    New-S7File $path "S7 duplicate $index"
                    $ticket = Start-S7Case $implementation "same-name-$index" $path @($path) '' $null
                    $ticket | Add-Member -NotePropertyName ShellFields -NotePropertyValue $(if ($ticket.Pair) {
                        Get-S7ShellFields $ticket.Item $ticket.Original $ticket.Pair.Data
                    })
                    $ticket
                })
                # Both delete helpers have exited. Restore their receipts in reverse order.
                foreach ($index in 1,0) {
                    $ticket = $tickets[$index]
                    End-S7Case $ticket
                }
            }
        }
    }
} finally {
    [Environment]::SetEnvironmentVariable('S7_DISPOSABLE_PROFILE', $priorDisposableMarker)
    if ($activeOperations.Count -or $pinUncertain) {
        Write-S7 @{ Kind = 'preserved unresolved fixtures'; ActiveOperations = $activeOperations.Count
            PinUncertain = $pinUncertain }
    } else {
        for ($index = $owned.Count - 1; $index -ge 0; $index--) {
            Remove-S7TestItem $owned[$index]
        }
    }
}

$after = @(Get-S7Snapshot $shell ($validatedReceipts.ToArray()))
if (($expected | ConvertTo-Json -Depth 5 -Compress) -cne ($after | ConvertTo-Json -Depth 5 -Compress)) {
    throw 'Bin or actual pin membership did not return to baseline'
}
Write-S7 @{ Kind = 'endpoint comparison'; DifferenceRows = 0; After = $after }
