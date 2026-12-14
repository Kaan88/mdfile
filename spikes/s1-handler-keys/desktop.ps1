$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'guest-identity.psm1')
Confirm-SpikeGuest -EntryPoint 'desktop.ps1' -Directory $PSScriptRoot
Set-Location -LiteralPath $PSScriptRoot
$host.UI.RawUI.WindowTitle = 'mdfile guest spike driver'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms
Add-Type -Namespace Spike -Name Desktop -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll")]
public static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
[System.Runtime.InteropServices.DllImport("user32.dll")]
public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
[System.Runtime.InteropServices.DllImport("user32.dll")]
public static extern bool SetForegroundWindow(IntPtr window);
[System.Runtime.InteropServices.DllImport("user32.dll")]
public static extern uint GetDpiForSystem();
'@

function Key([byte[]] $Keys) {
    foreach ($k in $Keys) { [Spike.Desktop]::keybd_event($k, 0, 0, [UIntPtr]::Zero) }
    for ($i = $Keys.Count - 1; $i -ge 0; $i--) {
        [Spike.Desktop]::keybd_event($Keys[$i], 0, 2, [UIntPtr]::Zero)
    }
    Start-Sleep -Milliseconds 220
}

function Click([int] $X, [int] $Y, [int] $Count = 1, [switch] $Right) {
    [Windows.Forms.Cursor]::Position = [Drawing.Point]::new($X, $Y)
    for ($i = 0; $i -lt $Count; $i++) {
        [Spike.Desktop]::mouse_event($(if ($Right) { 8 } else { 2 }), 0, 0, 0, [UIntPtr]::Zero)
        [Spike.Desktop]::mouse_event($(if ($Right) { 16 } else { 4 }), 0, 0, 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 80
    }
}

function Paste([string] $Value) {
    [Windows.Forms.Clipboard]::SetText($Value)
    Key @(0x11,0x56)
}

function RunBox([string] $Command) {
    Key @(0x5B,0x52)
    Start-Sleep -Milliseconds 300
    Paste $Command
    Key 0x0D
}

function Windows {
    $shell = New-Object -ComObject Shell.Application
    foreach ($item in $shell.Windows()) {
        try {
            $selected = @($item.Document.SelectedItems() | ForEach-Object Path)
            [pscustomobject]@{
                HWND = $item.HWND
                Title = $item.LocationName
                URL = $item.LocationURL
                Path = $item.Document.Folder.Self.Path
                Selection = $selected -join ', '
            }
        } catch { "Shell.Windows entry: $_" }
    }
}

function CloseFolders {
    $shell = New-Object -ComObject Shell.Application
    foreach ($item in @($shell.Windows())) {
        try { if ($item.FullName -like '*\explorer.exe') { $item.Quit() } } catch {}
    }
    Start-Sleep -Milliseconds 500
}

function Elements([string] $Name) {
    $root = [Windows.Automation.AutomationElement]::RootElement
    $condition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::NameProperty, $Name)
    foreach ($e in $root.FindAll([Windows.Automation.TreeScope]::Descendants, $condition)) {
        $e.Current | Select-Object Name, ClassName, AutomationId, ProcessId, IsOffscreen, BoundingRectangle
    }
}

while (!(Test-Path -LiteralPath stop-desktop-driver)) {
    if (Test-Path -LiteralPath command.ps1) {
        try {
            Move-Item -LiteralPath command.ps1 -Destination running.ps1 -Force
            & .\running.ps1 *>&1 | Out-String -Width 260 | Set-Content -LiteralPath outcome.tmp
        } catch {
            $_ | Out-String | Set-Content -LiteralPath outcome.tmp
        }
        Move-Item -LiteralPath outcome.tmp -Destination outcome.txt -Force
    }
    Start-Sleep -Milliseconds 180
}
