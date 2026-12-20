[CmdletBinding(SupportsShouldProcess)]
param(
    [switch]$Uninstall,
    [ValidatePattern('\Amdfile-s5-spike-[0-9a-f]{32}\z')][string]$InstallName,
    [string[]]$Drives = @('C'),
    [ValidateRange(5, 3600)][int]$IdleSeconds = 60,
    [ValidateRange(64, 8192)][int]$MemoryMiB = 3072
)

$ErrorActionPreference = 'Stop'
$s5Identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$s5Principal = [Security.Principal.WindowsPrincipal]::new($s5Identity)
if ($s5Principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Start the launcher from a regular, unelevated PowerShell session under the installing account.'
}
if (!$Uninstall) {
    if ($PSBoundParameters.ContainsKey('InstallName')) { throw 'InstallName is only for resuming partial removal.' }
    $InstallName = 'mdfile-s5-spike-' + [Guid]::NewGuid().ToString('N')
}
$s5Script = if ($Uninstall) { 'uninstall.ps1' } else { 'install.ps1' }
$s5Names = @($s5Script, 'service-admin.ps1', 's5-admin.exe')
if (!$Uninstall) { $s5Names += 's5-service.exe' }
$s5Hashes = foreach ($s5File in $s5Names) {
    $s5Relative = if ($s5File.EndsWith('.exe')) { "target\release\$s5File" } else { $s5File }
    $s5Input = [IO.File]::Open([IO.Path]::Combine($PSScriptRoot, $s5Relative), [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    $s5Sha = [Security.Cryptography.SHA256]::Create()
    try { [BitConverter]::ToString($s5Sha.ComputeHash($s5Input)).Replace('-', '') }
    finally { $s5Sha.Dispose(); $s5Input.Dispose() }
}
$s5Run = $PSCmdlet.ShouldProcess('protected S5 staging in Program Files', "Request Administrator approval to run verified $s5Script")

# Serialize only data. The elevated PowerShell initially executes this inline source, so it
# never dot-sources/executes anything from the checkout before checking the staged copies.
$s5Mode = if ($s5Run) { 'apply' } else { 'preview' }
$s5Fields = @($s5Mode, $PSScriptRoot, $s5Script, $s5Identity.User.Value, ($Drives -join ','), [string]$IdleSeconds, $InstallName, [string]$MemoryMiB) + $s5Hashes
$s5Payload = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(($s5Fields -join "`n")))
$s5Bootstrap = @'
$ErrorActionPreference = 'Stop'
function New-S5DirectoryApi {
    # Reflection.Emit binds the existing Win32 function in memory, without a C# compiler,
    # temporary assembly files, or any code from the checkout.
    $a = [AppDomain]::CurrentDomain.DefineDynamicAssembly([Reflection.AssemblyName]::new('S5Bootstrap'), [Reflection.Emit.AssemblyBuilderAccess]::Run)
    $t = $a.DefineDynamicModule('S5Bootstrap').DefineType('S5NativeDirectory', [Reflection.TypeAttributes]::Public)
    $m = $t.DefinePInvokeMethod('CreateDirectoryW', 'kernel32.dll',
        [Reflection.MethodAttributes]'Public,Static,PinvokeImpl', [Reflection.CallingConventions]::Standard,
        [int], [type[]]@([string], [IntPtr]), [Runtime.InteropServices.CallingConvention]::Winapi,
        [Runtime.InteropServices.CharSet]::Unicode)
    $m.SetImplementationFlags($m.GetMethodImplementationFlags() -bor [Reflection.MethodImplAttributes]::PreserveSig)
    return $t.CreateType()
}

function New-S5PrivateStage([string]$Path, [type]$Api) {
    $sd = [Security.AccessControl.RawSecurityDescriptor]::new('O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)')
    $bytes = [byte[]]::new($sd.BinaryLength)
    $sd.GetBinaryForm($bytes, 0)
    $pin = [Runtime.InteropServices.GCHandle]::Alloc($bytes, [Runtime.InteropServices.GCHandleType]::Pinned)
    $p = [IntPtr]::Size
    $attrs = [Runtime.InteropServices.Marshal]::AllocHGlobal(3 * $p)
    try {
        [Runtime.InteropServices.Marshal]::WriteInt32($attrs, 0, (3 * $p))
        [Runtime.InteropServices.Marshal]::WriteIntPtr($attrs, $p, $pin.AddrOfPinnedObject())
        [Runtime.InteropServices.Marshal]::WriteInt32($attrs, (2 * $p), 0)
        # Atomic creation with the DACL. CreateDirectoryW fails for any existing name.
        if ($Api::CreateDirectoryW($Path, $attrs) -eq 0) { throw 'S5 staging directory creation failed or the name already exists.' }
    } finally {
        [Runtime.InteropServices.Marshal]::FreeHGlobal($attrs)
        $pin.Free()
    }
}

function Assert-S5Hash([string]$Path, [string]$Expected) {
    $stream = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $actual = [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '')
        if ($actual -cne $Expected) { throw "SHA-256 mismatch for $([IO.Path]::GetFileName($Path))." }
    } finally { $sha.Dispose(); $stream.Dispose() }
}

function Copy-S5Input([string]$From, [string]$To, [long]$Limit) {
    $inputFile = [IO.File]::Open($From, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    try {
        if ($inputFile.Length -lt 1 -or $inputFile.Length -gt $Limit) { throw 'S5 input file size is out of bounds.' }
        $outputFile = [IO.File]::Open($To, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        try { $inputFile.CopyTo($outputFile); $outputFile.Flush($true) } finally { $outputFile.Dispose() }
    } finally { $inputFile.Dispose() }
}

try {
    $fields = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($s5Payload)).Split("`n")
    $mode, $source, $script, $owner, $drives, $idle, $installName, $memory = $fields[0..7]
    if ($mode -cnotin @('preview', 'apply') -or $script -cnotin @('install.ps1', 'uninstall.ps1')) { throw 'Invalid S5 bootstrap manifest.' }
    $names = @($script, 'service-admin.ps1', 's5-admin.exe')
    if ($script -eq 'install.ps1') { $names += 's5-service.exe' }
    if ($fields.Count -ne (8 + $names.Count)) { throw 'Invalid S5 manifest length.' }
    if (($script -eq 'install.ps1' -or $installName) -and $installName -cnotmatch '\Amdfile-s5-spike-[0-9a-f]{32}\z') { throw 'Invalid S5 installation name.' }
    $hashes = $fields[8..($fields.Count - 1)]
    foreach ($hash in $hashes) { if ($hash -cnotmatch '^[A-F0-9]{64}$') { throw 'Invalid S5 manifest SHA-256.' } }
    $api = New-S5DirectoryApi
    if ($mode -eq 'preview') {
        for ($i = 0; $i -lt $names.Count; $i++) {
            $file = if ($names[$i].EndsWith('.exe')) { "target\release\$($names[$i])" } else { $names[$i] }
            Assert-S5Hash ([IO.Path]::Combine($source, $file)) $hashes[$i]
        }
        [Console]::WriteLine("Verified inline bootstrap and $($names.Count) input hashes in preview mode.")
        exit 0
    }
    $stage = [IO.Path]::Combine([Environment]::GetFolderPath('ProgramFiles'), ('mdfile-s5-stage-' + [Guid]::NewGuid().ToString('N')))
    New-S5PrivateStage $stage $api
    try {
        if ([IO.File]::GetAttributes($stage) -band [IO.FileAttributes]::ReparsePoint) { throw 'S5 staging is a reparse point.' }
        for ($i = 0; $i -lt $names.Count; $i++) {
            $exe = $names[$i].EndsWith('.exe')
            $file = if ($exe) { "target\release\$($names[$i])" } else { $names[$i] }
            $limit = if ($exe) { 32MB } else { 64KB }
            $copy = [IO.Path]::Combine($stage, $names[$i])
            Copy-S5Input ([IO.Path]::Combine($source, $file)) $copy $limit
            Assert-S5Hash $copy $hashes[$i]
        }
        $verified = [IO.Path]::Combine($stage, $script)
        if ($script -eq 'install.ps1') { & $verified -InstallName $installName -OwnerSid $owner -Drives ($drives.Split(',')) -IdleSeconds ([int]$idle) -MemoryMiB ([int]$memory) }
        elseif ($installName) { & $verified -InstallName $installName }
        else { & $verified }
    } finally {
        # A fresh directory with no untrusted writers. Never recurse or touch the source files.
        if (!([IO.File]::GetAttributes($stage) -band [IO.FileAttributes]::ReparsePoint)) {
            foreach ($name in $names) { [IO.File]::Delete([IO.Path]::Combine($stage, $name)) }
            [IO.Directory]::Delete($stage)
        }
    }
    exit 0
} catch {
    [Console]::Error.WriteLine($_.ToString())
    exit 1
}
'@
$s5Inline = "`$s5Payload = '$s5Payload'`n$s5Bootstrap"
$s5Encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($s5Inline))
$s5PowerShell = [IO.Path]::Combine([Environment]::SystemDirectory, 'WindowsPowerShell\v1.0\powershell.exe')
if (!$s5Run) {
    & $s5PowerShell -NoProfile -NonInteractive -EncodedCommand $s5Encoded
    if ($LASTEXITCODE) { throw 'S5 bootstrap preview failed.' }
    if ($Uninstall -and $InstallName) { & "$PSScriptRoot\uninstall.ps1" -InstallName $InstallName -WhatIf }
    elseif ($Uninstall) { & "$PSScriptRoot\uninstall.ps1" -WhatIf }
    else { & "$PSScriptRoot\install.ps1" -InstallName $InstallName -OwnerSid $s5Identity.User.Value -Drives $Drives -IdleSeconds $IdleSeconds -MemoryMiB $MemoryMiB -WhatIf }
    return
}

$s5Process = Start-Process -FilePath $s5PowerShell -Verb RunAs -WorkingDirectory ([Environment]::SystemDirectory) `
    -ArgumentList "-NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand $s5Encoded" -Wait -PassThru
if ($s5Process.ExitCode) { throw "The elevated S5 operation exited with code $($s5Process.ExitCode)." }
[Console]::WriteLine('The verified S5 operation completed.')
if (!$Uninstall) { [Console]::WriteLine("InstallName=$InstallName") }
