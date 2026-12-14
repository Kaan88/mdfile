
function Confirm-SpikeGuest {
    param([string] $EntryPoint, [string] $Directory)

    $expected = '3FC3CD06-B8CB-41B6-87F8-848491B128E4'
    $actual = (Get-CimInstance Win32_ComputerSystemProduct -ErrorAction Stop).UUID
    if ($actual -ne $expected -or $env:USERNAME -ne 'tester' -or
        $Directory -ne 'C:\Users\tester\mdfile-spikes') {
        throw 'This spike runs only in the mdfile-s1s2 tester guest.'
    }
    $time = [DateTime]::UtcNow.ToString('o')
    Add-Content -LiteralPath (Join-Path $Directory 'guest-identity.log') -Encoding UTF8 -Value "$time entry=$EntryPoint guest=mdfile-s1s2 uuid=$actual"
}
Export-ModuleMember -Function Confirm-SpikeGuest
