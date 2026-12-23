# Names every test that did not really run: the ones marked #[ignore], and the ones that
# passed after printing a line that starts "Skipping" because the machine lacks something.
# Reads the log that `test.ps1 -TestLog` writes. It reports; it never fails the job.
param([Parameter(Mandatory = $true)][string]$TestLog)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (!(Test-Path -LiteralPath $TestLog)) {
    Write-Host 'No test log: test.ps1 stopped before the tests.'
    exit 0
}
$found = [System.Collections.Generic.List[string]]::new()
$current = ''
$passed = 0
$failed = 0
foreach ($line in [System.IO.File]::ReadLines($TestLog)) {
    if ($line -match '^test (\S+)(?: - .+)? \.\.\. ignored(?:, (.+))?$') {
        $reason = if ($Matches.ContainsKey(2)) { $Matches[2] } else { 'marked #[ignore]' }
        $found.Add("$($Matches[1]): $reason")
    } elseif ($line -match '^---- (.+) stdout ----$') {
        $current = $Matches[1]
    } elseif ($line -match '^(successes|failures):$') {
        $current = ''
    } elseif ($line -match '^test result: \S+ (\d+) passed; (\d+) failed') {
        $passed += [int]$Matches[1]
        $failed += [int]$Matches[2]
        $current = ''
    } elseif ($current -and $line -match '^skipping ') {
        $found.Add("${current}: $line")
    }
}
$report = @("$passed passed, $failed failed, $($found.Count) skipped or partly skipped.", '')
$report += $found | ForEach-Object { "- $_" }
$report | Write-Host
if ($env:GITHUB_STEP_SUMMARY) { $report | Out-File -Append -Encoding utf8 $env:GITHUB_STEP_SUMMARY }
if ($env:GITHUB_ACTIONS) {
    foreach ($entry in $found) { Write-Host "::notice title=Test skipped::$entry" }
}
exit 0
