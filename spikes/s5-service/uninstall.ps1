[CmdletBinding(SupportsShouldProcess)]
param([ValidatePattern('\Amdfile-s5-spike-[0-9a-f]{32}\z')][string]$InstallName)

$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\service-admin.ps1"
$s5Args = @()
if ($InstallName) { $s5Args += $InstallName }
if (!$PSCmdlet.ShouldProcess("$s5Name and its registered directories", 'Disable starts, stop and deregister the service, then delete verified private files')) {
    & ([IO.Path]::Combine($PSScriptRoot, 'target\release\s5-admin.exe')) preview-uninstall @s5Args
    if ($LASTEXITCODE) { throw "S5 removal preview failed ($LASTEXITCODE)." }
    return
}

Assert-S5Staged $PSScriptRoot
& ([IO.Path]::Combine($PSScriptRoot, 's5-admin.exe')) uninstall @s5Args
if ($LASTEXITCODE) { throw "S5 fallback removal failed ($LASTEXITCODE)." }
