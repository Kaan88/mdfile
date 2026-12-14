param(
    [ValidateSet('Before', 'After')][string]$Phase = 'Before',
    [Parameter(Mandatory)][string]$Output,
    [string]$ReceiptLog
)

. "$PSScriptRoot\shell-read.ps1"
. "$PSScriptRoot\pin-control.ps1"

$shell = New-Object -ComObject Shell.Application
$receipts = @(if ($ReceiptLog) {
    Get-Content -LiteralPath $ReceiptLog | ForEach-Object { $_ | ConvertFrom-Json } |
        Where-Object Kind -eq 'validated receipt' | ForEach-Object Pair
})
$snapshot = Get-S7Snapshot $shell $receipts
$snapshot | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $Output -Encoding utf8
Write-Output "$Phase snapshot"
$snapshot | Format-Table Name,Count,SHA256,State -AutoSize
