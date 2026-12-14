# Spike harness only. The rollback journal has known round-trip flaws (see docs/spikes/s1-handler-keys.md); do not run it outside the disposable VM or reuse it.

param(
    [Parameter(Mandatory)]
    [ValidateSet('Install','Remove','Inspect')]
    [string] $Action
)

$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'guest-identity.psm1')
Confirm-SpikeGuest -EntryPoint "handler.ps1 $Action Registry64" -Directory $PSScriptRoot

$view = [Microsoft.Win32.RegistryView]::Registry64
$classes = 'Software\Classes'
$exe = Join-Path $PSScriptRoot 's1-handler-keys.exe'
$journalPath = Join-Path $PSScriptRoot 's1-registry-journal.json'
$commands = [ordered]@{
    "$classes\Folder\shell\open\command" = '"{0}" --open "%1"' -f $exe
    "$classes\Folder\shell\explore\command" = '"{0}" --open "%1"' -f $exe
    "$classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command" = '"{0}"' -f $exe
}
$allowedPrunePaths = @(
    foreach ($path in $commands.Keys) {
        for ($part = $path; $part -ne $classes; $part = Split-Path -Parent $part) {
            $part
        }
    }
)
$allowedPrunePaths = @($allowedPrunePaths | Sort-Object -Unique)

function Read-KeyValue($Key, [string] $Name) {
    if (!$Key -or $Key.GetValueNames() -notcontains $Name) {
        return [pscustomobject]@{ Exists=$false; Kind=$null; Data=$null }
    }
    $kind = $Key.GetValueKind($Name).ToString()
    $value = $Key.GetValue($Name, $null, 'DoNotExpandEnvironmentNames')
    $data = switch ($kind) {
        Binary { [Convert]::ToBase64String($value) }
        MultiString { ,([string[]]$value) }
        DWord { [string][int]$value }
        QWord { [string][long]$value }
        String { [string]$value }
        ExpandString { [string]$value }
        default { throw "Unsupported original registry type: $kind" }
    }
    [pscustomobject]@{ Exists=$true; Kind=$kind; Data=$data }
}

function Test-SameValue($Left, $Right) {
    if ($Left.Exists -ne $Right.Exists) { return $false }
    if (!$Left.Exists) { return $true }
    if ($Left.Kind -cne $Right.Kind) { return $false }
    if ($Left.Kind -eq 'MultiString') {
        $a = ConvertTo-Json -InputObject @($Left.Data) -Compress
        $b = ConvertTo-Json -InputObject @($Right.Data) -Compress
        return $a -ceq $b
    }
    return $Left.Data -ceq $Right.Data
}

function Restore-Value($Key, [string] $Name, $Snapshot) {
    if (!$Snapshot.Exists) {
        $Key.DeleteValue($Name, $false)
        return
    }
    $data = switch ($Snapshot.Kind) {
        Binary { ,([Convert]::FromBase64String([string]$Snapshot.Data)) }
        MultiString { ,([string[]]@($Snapshot.Data)) }
        DWord { [int]$Snapshot.Data }
        QWord { [long]$Snapshot.Data }
        String { [string]$Snapshot.Data }
        ExpandString { [string]$Snapshot.Data }
        default { throw "Unsupported journal type: $($Snapshot.Kind)" }
    }
    $Key.SetValue($Name, $data, [Microsoft.Win32.RegistryValueKind]$Snapshot.Kind)
}

function New-OwnedEntries($Base) {
    foreach ($command in $commands.GetEnumerator()) {
        $key = $Base.OpenSubKey($command.Key)
        try {
            foreach ($name in @('', 'DelegateExecute')) {
                $ownedData = if ($name -eq '') { $command.Value } else { '' }
                [pscustomobject]@{
                    Path=$command.Key
                    Name=$name
                    Baseline=(Read-KeyValue $key $name)
                    Owned=[pscustomobject]@{Exists=$true; Kind='String'; Data=$ownedData}
                }
            }
        } finally { if ($key) { $key.Dispose() } }
    }
}

function Save-Journal($Journal) {
    $bytes = [Text.Encoding]::UTF8.GetBytes(($Journal | ConvertTo-Json -Depth 8))
    $temp = $journalPath + '.' + [guid]::NewGuid().ToString('N') + '.tmp'
    try {
        $stream = [IO.File]::Open($temp, 'CreateNew', 'Write', 'None')
        try {
            $stream.Write($bytes, 0, $bytes.Length)
            $stream.Flush($true)
        } finally { $stream.Dispose() }
        [IO.File]::Move($temp, $journalPath)
    } finally {
        if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp }
    }
}

function Read-Journal {
    $j = Get-Content -LiteralPath $journalPath -Raw | ConvertFrom-Json
    if ($j.Version -ne 1 -or $j.Guest -ne 'mdfile-s1s2' -or
        $j.View -ne $view.ToString() -or @($j.Entries).Count -ne 6) {
        throw 'Unexpected registry journal metadata.'
    }
    $i = 0
    foreach ($command in $commands.GetEnumerator()) {
        foreach ($name in @('', 'DelegateExecute')) {
            $entry = $j.Entries[$i++]
            $data = if ($name -eq '') { $command.Value } else { '' }
            if ($entry.Path -cne $command.Key -or $entry.Name -cne $name -or
                !(Test-SameValue $entry.Owned ([pscustomobject]@{Exists=$true; Kind='String'; Data=$data})) -or
                $entry.Baseline.Exists -isnot [bool]) {
                throw 'Unexpected registry journal entry.'
            }
        }
    }
    foreach ($path in $j.AbsentPaths) {
        if ($allowedPrunePaths -cnotcontains $path) { throw 'Unexpected registry journal path.' }
    }
    $j
}

function Undo-OwnedWrites($Base, $Journal) {
    $conflicts = 0
    foreach ($entry in $Journal.Entries) {
        $key = $null
        try {
            $key = $Base.OpenSubKey($entry.Path, $true)
            $current = Read-KeyValue $key $entry.Name
            if (Test-SameValue $current $entry.Baseline) { continue }
            if (!(Test-SameValue $current $entry.Owned)) {
                $conflicts++
                Write-Warning "Preserved conflict at $($entry.Path) value '$($entry.Name)'"
                continue
            }
            Restore-Value $key $entry.Name $entry.Baseline
        } catch {
            $conflicts++
            Write-Warning "Rollback failed at $($entry.Path) value '$($entry.Name)': $_"
        } finally { if ($key) { $key.Dispose() } }
    }

    foreach ($path in ($Journal.AbsentPaths | Sort-Object Length -Descending)) {
        try {
            $key = $Base.OpenSubKey($path)
            if (!$key) { continue }
            try { $empty = $key.SubKeyCount -eq 0 -and $key.ValueCount -eq 0 }
            finally { $key.Dispose() }
            if ($empty) { $Base.DeleteSubKey($path, $false) }
        } catch {
            $conflicts++
            Write-Warning "Could not prune empty recorded key $path : $_"
        }
    }
    if ($conflicts -eq 0) { Remove-Item -LiteralPath $journalPath }
    return $conflicts
}

function Notify-Associations {
    if (!('S1.Association' -as [type])) {
        Add-Type -Namespace S1 -Name Association -MemberDefinition @"
[System.Runtime.InteropServices.DllImport("shell32.dll")]
public static extern void SHChangeNotify(uint id, uint flags, System.IntPtr a, System.IntPtr b);
"@
    }
    [S1.Association]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)
}

$base = [Microsoft.Win32.RegistryKey]::OpenBaseKey('CurrentUser', $view)
$mutex = [Threading.Mutex]::new($false, 'Global\mdfile-s1s2-handler-registry64')
$taken = $false
try {
    try { $taken = $mutex.WaitOne(0) }
    catch [Threading.AbandonedMutexException] { $taken = $true }
    if (!$taken) { throw 'Another handler operation holds the journal lock.' }
    Write-Host "$([DateTime]::UtcNow.ToString('o')) action=$Action guest=mdfile-s1s2 view=$view"

    if ($Action -eq 'Install') {
        if (!(Test-Path -LiteralPath $exe) -or (Test-Path -LiteralPath $journalPath)) {
            throw 'Expected the stub and no outstanding registry journal.'
        }
        $absent = @(
            foreach ($path in $allowedPrunePaths) {
                $key = $base.OpenSubKey($path)
                if ($key) { $key.Dispose() } else { $path }
            }
        )
        $journal = [pscustomobject]@{
            Version=1; Guest='mdfile-s1s2'; View=$view.ToString()
            CreatedUtc=[DateTime]::UtcNow.ToString('o')
            AbsentPaths=$absent; Entries=@(New-OwnedEntries $base)
        }
        Save-Journal $journal
        try {
            foreach ($entry in $journal.Entries) {
                $key = $base.CreateSubKey($entry.Path)
                try {
                    if (!(Test-SameValue (Read-KeyValue $key $entry.Name) $entry.Baseline)) {
                        throw "Baseline changed at $($entry.Path) value '$($entry.Name)'"
                    }
                    Restore-Value $key $entry.Name $entry.Owned
                } finally { $key.Dispose() }
            }
            Notify-Associations
        } catch {
            $failure = $_
            $conflicts = Undo-OwnedWrites $base $journal
            if ($conflicts) { Write-Warning "Rollback left $conflicts conflict(s). See $journalPath." }
            Notify-Associations
            throw $failure
        }
    }

    if ($Action -eq 'Remove' -and (Test-Path -LiteralPath $journalPath)) {
        $conflicts = Undo-OwnedWrites $base (Read-Journal)
        Notify-Associations
        if ($conflicts) { throw "Removal left $conflicts conflict(s). See $journalPath." }
    }

    foreach ($path in $commands.Keys) {
        $key = $base.OpenSubKey($path)
        try {
            [pscustomobject]@{
                View=$view.ToString(); Key=$path; KeyPresent=($null -ne $key)
                Command=(Read-KeyValue $key '')
                DelegateExecute=(Read-KeyValue $key 'DelegateExecute')
            }
        } finally { if ($key) { $key.Dispose() } }
    }
} finally {
    if ($taken) { $mutex.ReleaseMutex() }
    $mutex.Dispose()
    $base.Dispose()
}
