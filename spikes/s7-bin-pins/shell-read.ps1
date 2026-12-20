$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
. "$PSScriptRoot\bin-evidence.ps1"
$quickId = 'shell:::{679F85CB-0220-4080-B29B-5540CC05AAB6}'
$homeId = 'shell:::{F874310E-B6B7-47DC-BC84-B9E6B38F5903}'
$unpinLabel = 'Unpin from Quick access'
$accountSid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value

function Get-S7Namespace($Shell, $Id) {
    $folder = $Shell.NameSpace($Id)
    if ($null -eq $folder) { throw 'Shell namespace unavailable' }
    $folder
}

function Get-S7PinFolders($Shell, $Id) {
    $folder = Get-S7Namespace $Shell $Id
    $items = $folder.Items()
    # SHCONTF_FOLDERS. The default mixed view also marks some recent rows as folders.
    $items.Filter(0x20, '*')
    foreach ($item in $items) {
        if ($item.IsFolder) { $item }
    }
}

function Get-S7Pins($Shell, $Id) {
    foreach ($item in Get-S7PinFolders $Shell $Id) {
        $verbs = @($item.Verbs() | ForEach-Object { $_.Name.Replace('&', '') })
        if ($verbs -contains $unpinLabel) { $item }
    }
}

function Get-S7Fingerprint {
    param([string]$Name, [AllowEmptyCollection()][string[]]$Rows, [switch]$Ordered)
    if (!$Ordered) { [Array]::Sort($Rows, [StringComparer]::Ordinal) }
    $serialized = ConvertTo-Json -InputObject $Rows -Compress
    $digest = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData(
        [Text.Encoding]::UTF8.GetBytes($serialized))).ToLowerInvariant()
    [pscustomobject]@{ Name = $Name; Count = $Rows.Count; SHA256 = $digest; State = 'read' }
}

function Get-S7BinDir([string]$DriveRoot) {
    Join-Path $DriveRoot ('$Recycle.Bin\' + $accountSid)
}

function Get-S7RawNames([string]$Bin) {
    try {
        foreach ($entry in [IO.Directory]::EnumerateFileSystemEntries($Bin)) {
            $name = [IO.Path]::GetFileName($entry)
            if ($name -match '^\$[RI]') { $name }
        }
    } catch {
        if ($_.Exception.GetBaseException() -isnot [IO.DirectoryNotFoundException]) { throw }
    }
}

function Get-S7BinSnapshot($Shell, [object[]]$Receipts = @()) {
    $recycle = Get-S7Namespace $Shell 10
    $rows = @(foreach ($item in $recycle.Items()) { [string]$item.Path })
    if ($rows -contains '') { throw 'Recycle Bin item did not have a shell path' }
    Get-S7Fingerprint 'Recycle Bin (shell)' $rows

    foreach ($drive in [IO.DriveInfo]::GetDrives()) {
        if ($drive.DriveType -in 'Fixed', 'Removable' -and $drive.IsReady) {
            $bin = Get-S7BinDir $drive.Name
            $names = @(Get-S7RawNames $bin)
            $item = Get-S7Fingerprint "$($drive.Name) raw names" $names
            if (![IO.Directory]::Exists($bin)) { $item.State = 'no user bin folder' }
            $item
            $metadata = @(foreach ($name in $names) {
                $binPath = Join-Path $bin $name
                if ($name -like '$I*') {
                    $record = Read-S7Record $binPath
                    [ordered]@{
                        Name = $name; Bytes = $record.Bytes; FileTime = $record.FileTime
                        OriginalPathSha256 = Get-S7Sha256 ([Text.Encoding]::Unicode.GetBytes($record.Original))
                        RecordSha256 = $record.SHA256
                    }
                } else {
                    $receipt = @($Receipts | Where-Object { $_.Payload -ieq $binPath })
                    if ($receipt.Count -gt 1) { throw 'Duplicate receipt for an endpoint payload' }
                    $manifest = if ($receipt.Count -eq 1) {
                        $recordName = '$I' + $name.Substring(2)
                        $record = Read-S7Record (Join-Path $bin $recordName)
                        if ($recordName -ine $receipt[0].RecordName -or $record.Hex -cne $receipt[0].RecordHex -or
                            !(Test-S7FixtureOriginal $record.Original)) { throw 'Endpoint payload receipt changed' }
                        Get-S7PayloadManifest $binPath $receipt[0].Parts
                    }
                    [ordered]@{
                        Name = $name
                        Bytes = if ([IO.File]::Exists($binPath)) { [IO.FileInfo]::new($binPath).Length }
                        FixturePayloadSha256 = if ($manifest) { $manifest.SHA256 }
                    }
                }
            })
            $metadata = @($metadata | Sort-Object { $_.Name } -CaseSensitive)
            $metadataRows = @($metadata | ForEach-Object { ConvertTo-Json -InputObject $_ -Compress })
            $fingerprint = Get-S7Fingerprint "$($drive.Name) raw item metadata" $metadataRows
            $fingerprint.State = $item.State
            $fingerprint | Add-Member -NotePropertyName Items -NotePropertyValue $metadata
            $fingerprint
        }
    }
}

function Get-S7Snapshot($Shell, [object[]]$Receipts = @()) {
    Get-S7BinSnapshot $Shell $Receipts
    $pins = Get-S7PinMembership
    foreach ($source in @(@('Quick access pins','Quick'), @('Home pins','Home'))) {
        $rows = @($pins.($source[1]))
        if ($rows -contains '') { throw 'Pinned item did not have a shell path' }
        if (@($rows | Sort-Object -Unique).Count -ne $rows.Count) { throw 'Duplicate pinned item in shell view' }
        Get-S7Fingerprint $source[0] $rows -Ordered
    }
}
