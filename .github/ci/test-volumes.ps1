# Gives the file operation tests two volumes of their own on a runner: a second NTFS one,
# for moves between volumes, and a FAT32 one, where files have no identity and no streams.
# Both are small VHDs, attached with diskpart. The tests find them through
# MDFILE_TEST_SECOND_VOLUME and MDFILE_TEST_FAT_VOLUME; without those they say "skipping".
#
#   test-volumes.ps1 -Folder <folder>            make and attach them, set the variables
#   test-volumes.ps1 -Folder <folder> -Detach    detach them and delete the files

param(
    [Parameter(Mandatory)][string]$Folder,
    [switch]$Detach
)

$ErrorActionPreference = 'Stop'

$volumes = @(
    @{ Name = 'mdfile-ntfs'; Format = 'NTFS'; Variable = 'MDFILE_TEST_SECOND_VOLUME' }
    @{ Name = 'mdfile-fat'; Format = 'FAT32'; Variable = 'MDFILE_TEST_FAT_VOLUME' }
)

function Invoke-Diskpart([string[]]$Commands) {
    $script = Join-Path $Folder 'diskpart.txt'
    Set-Content -Path $script -Value $Commands -Encoding ascii
    $output = diskpart /s $script
    $code = $LASTEXITCODE
    Remove-Item $script
    if ($code -ne 0) {
        $output | Write-Host
        throw "diskpart failed with exit code $code"
    }
}

New-Item -ItemType Directory -Force $Folder | Out-Null

if ($Detach) {
    foreach ($volume in $volumes) {
        $file = Join-Path $Folder "$($volume.Name).vhd"
        if (Test-Path $file) {
            Invoke-Diskpart "select vdisk file=""$file""", 'detach vdisk'
            Remove-Item $file
        }
    }
    exit 0
}

foreach ($volume in $volumes) {
    $file = Join-Path $Folder "$($volume.Name).vhd"
    $used = [IO.DriveInfo]::GetDrives().Name.Substring(0, 1)
    $letter = [char[]](84..90) | Where-Object { $used -notcontains "$_" } | Select-Object -First 1
    if (-not $letter) { throw 'no free drive letter between T and Z' }
    Invoke-Diskpart @(
        "create vdisk file=""$file"" maximum=256 type=expandable"
        "select vdisk file=""$file"""
        'attach vdisk'
        'create partition primary'
        "format fs=$($volume.Format) label=MDTEST quick"
        "assign letter=$letter"
    )
    $root = "${letter}:\"
    $format = [IO.DriveInfo]::new($root).DriveFormat
    if ($format -ne $volume.Format) { throw "$root is $format, not $($volume.Format)" }
    # The tests work in a folder, not in the root with its System Volume Information.
    $work = Join-Path $root 'work'
    New-Item -ItemType Directory $work | Out-Null
    "$($volume.Variable)=$work" >> $env:GITHUB_ENV
    Write-Host "$($volume.Variable)=$work ($format)"
}
exit 0
