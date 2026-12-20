[CmdletBinding(SupportsShouldProcess)]
param(
    [Parameter(Mandatory)][string]$OwnerSid,
    [Parameter(Mandatory)][ValidatePattern('\Amdfile-s5-spike-[0-9a-f]{32}\z')][string]$InstallName,
    [string[]]$Drives = @('C'),
    [ValidateRange(5, 3600)][int]$IdleSeconds = 60,
    [ValidateRange(64, 8192)][int]$MemoryMiB = 3072
)

$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\service-admin.ps1"
$s5Sid = [Security.Principal.SecurityIdentifier]::new($OwnerSid).Value
if ($s5Sid -ne $OwnerSid -or $s5Sid -in @('S-1-5-18', 'S-1-5-32-544')) { throw 'Pass the installing account SID.' }
if (!$Drives.Count) { throw 'Pass one or more fixed NTFS drive letters.' }
$s5Seen = @{}
foreach ($s5Drive in $Drives) {
    if ($s5Drive -cnotmatch '^[A-Z]$' -or $s5Seen.ContainsKey($s5Drive)) { throw 'Use distinct uppercase drive letters.' }
    $s5Seen[$s5Drive] = $true
}
$s5Image = [IO.Path]::Combine($s5ProgramFiles, $InstallName, 's5-service.exe')
$s5DataDir = [IO.Path]::Combine([Environment]::GetFolderPath('CommonApplicationData'), $InstallName)
if (!$PSCmdlet.ShouldProcess("$s5Name (drives $($Drives -join ','), ceiling $MemoryMiB MiB). $s5Image and $s5DataDir", 'Install demand-start LocalSystem with a reduced privilege list and private ACLs')) {
    & ([IO.Path]::Combine($PSScriptRoot, 'target\release\s5-admin.exe')) preview-install $InstallName
    if ($LASTEXITCODE) { throw "S5 install preflight failed ($LASTEXITCODE)." }
    return
}

Assert-S5Staged $PSScriptRoot
& ([IO.Path]::Combine($PSScriptRoot, 's5-admin.exe')) install $InstallName $s5Sid ($Drives -join ',') $IdleSeconds $MemoryMiB
if ($LASTEXITCODE) { throw "S5 installation failed ($LASTEXITCODE)." }
[Console]::WriteLine("Installed $s5Name for $($Drives -join ', '). The service is stopped and its idle timeout is $IdleSeconds seconds.")
[Console]::WriteLine("InstallName=$InstallName  Image=$s5Image  Data=$s5DataDir")
[Console]::WriteLine('The enrolled account can search every indexed filename, including names it normally cannot list.')
