# Bound every shell verb and membership read to a dedicated child. A timed-out
# COM call may still take effect in Explorer, so the caller must reconcile.
function Invoke-S7PinWorker([string]$Action, [string]$Path = '') {
    $start = [Diagnostics.ProcessStartInfo]::new((Join-Path $PSHOME 'pwsh.exe'))
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.StandardOutputEncoding = [Text.Encoding]::UTF8
    $start.StandardErrorEncoding = [Text.Encoding]::UTF8
    foreach ($arg in '-NoLogo','-NoProfile','-NonInteractive','-STA','-File',
        (Join-Path $PSScriptRoot 'pin-worker.ps1'),'-Action',$Action) {
        $start.ArgumentList.Add($arg)
    }
    if ($Path) {
        $start.ArgumentList.Add('-Fixture')
        $start.ArgumentList.Add($Path)
    }
    $child = [Diagnostics.Process]::Start($start)
    try {
        $stdout = $child.StandardOutput.ReadToEndAsync()
        $stderr = $child.StandardError.ReadToEndAsync()
        if (!$child.WaitForExit(15000)) {
            try { $child.Kill() } catch [InvalidOperationException] {}
            return [pscustomobject]@{ Status = 'timeout'; Data = $null }
        }
        if (!$stdout.Wait(1000) -or !$stderr.Wait(1000) -or $child.ExitCode -ne 0) {
            return [pscustomobject]@{ Status = 'failed'; Data = $null }
        }
        $data = $stdout.GetAwaiter().GetResult() | ConvertFrom-Json
        if ($data.Action -cne $Action) { throw 'Unexpected pin worker receipt' }
        [pscustomobject]@{ Status = 'completed'; Data = $data }
    } finally { $child.Dispose() }
}

function Get-S7PinMembership {
    $reply = Invoke-S7PinWorker 'Snapshot'
    if ($reply.Status -ne 'completed') { throw "Actual pin membership unavailable ($($reply.Status))" }
    $reply.Data
}

function Test-S7PinTransition($Before, $After, [string]$Fixture) {
    foreach ($view in 'Quick','Home') {
        $original = @($Before.$view)
        $current = @($After.$view)
        if (@($original | Where-Object { $_ -ieq $Fixture }).Count -ne 0 -or
            @($current | Where-Object { $_ -ieq $Fixture }).Count -ne 1) { return $false }
        $remaining = @($current | Where-Object { $_ -ine $Fixture })
        if ((ConvertTo-Json -InputObject $original -Compress) -cne
            (ConvertTo-Json -InputObject $remaining -Compress)) { return $false }
    }
    return $true
}
