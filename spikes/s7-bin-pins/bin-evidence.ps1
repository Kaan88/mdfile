function Get-S7Sha256([byte[]]$Bytes) {
    [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($Bytes)).ToLowerInvariant()
}

function Read-S7Record([string]$Path) {
    if ([IO.File]::GetAttributes($Path) -band [IO.FileAttributes]::ReparsePoint) {
        throw 'Unexpected $I reparse point'
    }
    $stream = [IO.File]::OpenRead($Path)
    try {
        if ($stream.Length -lt 26 -or $stream.Length -gt 128KB) { throw 'Invalid $I record length' }
        $bytes = [byte[]]::new($stream.Length)
        $stream.ReadExactly($bytes, 0, $bytes.Length)
    } finally { $stream.Dispose() }
    ConvertFrom-S7Record $bytes
}

function ConvertFrom-S7Record([byte[]]$Bytes) {
    if ($Bytes.Length -lt 26) { throw 'Short $I record' }
    $version = [BitConverter]::ToInt64($Bytes, 0)
    $start = switch ($version) { 1 { 24 } 2 { 28 } default { throw 'Unknown $I version' } }
    if ($Bytes.Length -lt $start -or ($Bytes.Length - $start) % 2) { throw 'Malformed $I record' }
    $original = [Text.Encoding]::Unicode.GetString($Bytes, $start, $Bytes.Length - $start).Split([char]0)[0]
    $filetime = [BitConverter]::ToInt64($Bytes, 16)
    [pscustomobject]@{
        Version = $version
        Bytes = [BitConverter]::ToInt64($Bytes, 8)
        FileTime = $filetime
        Date = [datetime]::FromFileTimeUtc($filetime)
        Original = $original
        Hex = [Convert]::ToHexString($Bytes).ToLowerInvariant()
        SHA256 = Get-S7Sha256 $Bytes
    }
}

function Assert-S7PlainPath([string]$Path) {
    for ($part = [IO.Path]::GetFullPath($Path); $part; $part = [IO.Path]::GetDirectoryName($part)) {
        if ([IO.File]::GetAttributes($part) -band [IO.FileAttributes]::ReparsePoint) {
            throw 'Unexpected reparse point on evidence path'
        }
    }
}

function Test-S7FixtureOriginal([string]$Path) {
    if ($Path.StartsWith('\\?\', [StringComparison]::Ordinal)) { $Path = $Path.Substring(4) }
    foreach ($root in ([IO.Path]::GetFullPath((Join-Path $env:TEMP 's7-spike')) + '\'), 'D:\s7-spike\') {
        if ($Path.StartsWith($root, [StringComparison]::Ordinal) -and
            $Path.Substring($root.Length) -cmatch '^s7-test-[^\\/:]+(\\s7-test-[^\\/:]+)*$') { return $true }
    }
    return $false
}

function Get-S7PayloadManifest([string]$Root, [string[]]$Parts) {
    Assert-S7PlainPath $Root
    if ($Parts -cnotcontains '.') { throw 'Manifest missing root' }
    $paths = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($part in $Parts) {
        if ($part -cne '.' -and ($part -cnotmatch '^s7-test-[^\\/:]+(\\s7-test-[^\\/:]+)*$')) {
            throw 'Manifest contains a path outside the fixture'
        }
        if (!$paths.Add([IO.Path]::GetFullPath([IO.Path]::Combine($Root, $part)))) {
            throw 'Duplicate manifest path'
        }
    }
    $rows = @(foreach ($part in $Parts) {
        $path = [IO.Path]::GetFullPath([IO.Path]::Combine($Root, $part))
        Assert-S7PlainPath $path
        $attrs = [IO.File]::GetAttributes($path)
        if ($attrs -band [IO.FileAttributes]::Directory) {
            foreach ($child in [IO.Directory]::EnumerateFileSystemEntries($path)) {
                if (!$paths.Contains($child)) { throw 'Payload tree contains an unexpected entry' }
            }
            [ordered]@{ Part = $part; Type = 'directory'; Bytes = 0; SHA256 = $null }
        } else {
            $stream = [IO.File]::OpenRead($path)
            try {
                [ordered]@{
                    Part = $part; Type = 'file'; Bytes = $stream.Length
                    SHA256 = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($stream)).ToLowerInvariant()
                }
            } finally { $stream.Dispose() }
        }
    })
    [pscustomobject]@{
        Bytes = [int64](($rows | ForEach-Object { $_.Bytes } | Measure-Object -Sum).Sum)
        SHA256 = Get-S7Sha256 ([Text.Encoding]::UTF8.GetBytes((ConvertTo-Json -InputObject $rows -Compress)))
    }
}
