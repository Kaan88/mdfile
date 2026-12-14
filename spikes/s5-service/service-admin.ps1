$s5Name = 'mdfile-s5-spike'
$s5ProgramFiles = [Environment]::GetFolderPath('ProgramFiles')

function Assert-S5Staged([string]$ScriptDirectory) {
    $s5Identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $s5Principal = [Security.Principal.WindowsPrincipal]::new($s5Identity)
    if (!$s5Principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Run the verified launcher from the installing account, or use -WhatIf.'
    }
    if (![string]::Equals([IO.Path]::GetDirectoryName($ScriptDirectory), $s5ProgramFiles, [StringComparison]::OrdinalIgnoreCase) -or
        [IO.Path]::GetFileName($ScriptDirectory) -cnotmatch '^mdfile-s5-stage-[0-9a-f]{32}$' -or
        ([IO.File]::GetAttributes($ScriptDirectory) -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Use the verified S5 launcher to run from protected staging.'
    }
}

