param(
    [Parameter(Mandatory)][ValidateSet('Snapshot','Pin','Unpin')][string]$Action,
    [string]$Fixture
)
. "$PSScriptRoot\shell-read.ps1"

$shell = New-Object -ComObject Shell.Application
if ($Action -eq 'Snapshot') {
    . "$PSScriptRoot\dest-list.ps1"
    $quick = @(Get-S7Pins $shell $quickId | ForEach-Object { [string]$_.Path })
    $homePins = @(Get-S7Pins $shell $homeId | ForEach-Object { [string]$_.Path })
    $store = Get-S7DestList $quickStore
    if ($quick.Count -ne $store.PinCount -or $homePins.Count -ne $store.PinCount) {
        throw 'Shell verb classification and DestList pin count disagree'
    }
    [ordered]@{
        Action = $Action
        Quick = $quick
        Home = $homePins
    } | ConvertTo-Json -Compress
    return
}

$root = [IO.Path]::GetFullPath((Join-Path $env:TEMP 's7-spike'))
if ([Environment]::GetEnvironmentVariable('S7_DISPOSABLE_PROFILE') -cne '1' -or
    !$Fixture -or [IO.Path]::GetDirectoryName($Fixture) -cne $root -or
    [IO.Path]::GetFileName($Fixture) -cnotmatch '^s7-test-pin-[0-9a-f]{32}$' -or
    ![IO.Directory]::Exists($Fixture)) {
    throw 'Pin mutation requires a disposable profile and the exact fresh S7 fixture'
}
Assert-S7PlainPath $Fixture
if ($Action -eq 'Pin') {
    $item = (Get-S7Namespace $shell $root).ParseName([IO.Path]::GetFileName($Fixture))
    if ($null -eq $item -or $item.Path -cne $Fixture) { throw 'Exact pin fixture unavailable' }
    $item.InvokeVerb('pintohome')
} else {
    $items = @(Get-S7Pins $shell $quickId | Where-Object { $_.Path -ieq $Fixture })
    if ($items.Count -ne 1) { throw 'Exact active pin unavailable' }
    $items[0].InvokeVerb('unpinfromhome')
}
@{ Action = $Action; Fixture = $Fixture } | ConvertTo-Json -Compress
