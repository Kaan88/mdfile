# Spike diagnostics for the known Quick access store. This parser is not a product API.
$quickStore = Join-Path $env:APPDATA 'Microsoft\Windows\Recent\AutomaticDestinations\f01b4d95cf55d32a.automaticDestinations-ms'
if (-not ('S7DestList' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;

public static class S7DestList {
    [ComImport, Guid("0000000b-0000-0000-C000-000000000046")]
    [InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IStorage {
        void CreateStream([MarshalAs(UnmanagedType.LPWStr)] string name, int mode, int a, int b, out IStream stream);
        void OpenStream([MarshalAs(UnmanagedType.LPWStr)] string name, IntPtr reserved, int mode, int b, out IStream stream);
    }

    [DllImport("ole32.dll", CharSet = CharSet.Unicode, PreserveSig = false)]
    private static extern void StgOpenStorage(string name, IntPtr priority, int mode, IntPtr exclude, int reserved, out IStorage storage);

    public static byte[] Read(string name) {
        const int SHARE_DENY_WRITE = 0x20;
        const int SHARE_EXCLUSIVE = 0x10;
        StgOpenStorage(name, IntPtr.Zero, SHARE_DENY_WRITE, IntPtr.Zero, 0, out IStorage storage);
        try {
            storage.OpenStream("DestList", IntPtr.Zero, SHARE_EXCLUSIVE, 0, out IStream stream);
            try {
                stream.Stat(out STATSTG stat, 1);
                if (stat.cbSize < 32 || stat.cbSize > 32 * 1024 * 1024) throw new InvalidOperationException("Invalid DestList size");
                var bytes = new byte[(int)stat.cbSize];
                IntPtr fetched = Marshal.AllocHGlobal(sizeof(int));
                try {
                    stream.Read(bytes, bytes.Length, fetched);
                    if (Marshal.ReadInt32(fetched) != bytes.Length) throw new InvalidOperationException("Short DestList read");
                } finally { Marshal.FreeHGlobal(fetched); }
                return bytes;
            } finally { Marshal.ReleaseComObject(stream); }
        } finally { Marshal.ReleaseComObject(storage); }
    }
}
'@
}

function Get-S7DestList([string]$Path) {
    $data = [S7DestList]::Read($Path)
    $version = [BitConverter]::ToUInt32($data, 0)
    if ($version -notin 3,4,6) { throw "Unexpected Quick access DestList version $version" }
    $entryCount = [BitConverter]::ToUInt32($data, 4)
    $pinCount = [BitConverter]::ToUInt32($data, 8)
    $entries = @(for ($offset = 32; $offset -lt $data.Length;) {
        if ($offset + 134 -gt $data.Length) { throw 'Truncated DestList entry' }
        $pinIndex = [BitConverter]::ToInt32($data, $offset + 108)
        $pathBytes = [BitConverter]::ToUInt16($data, $offset + 128) * 2
        if ($offset + 134 + $pathBytes -gt $data.Length) { throw 'Truncated DestList path' }
        $embeddedPath = [Text.Encoding]::Unicode.GetString($data, $offset + 130, $pathBytes)
        $shellDataSize = [BitConverter]::ToUInt32($data, $offset + 130 + $pathBytes)
        [pscustomobject]@{ Path = $embeddedPath; PinIndex = $pinIndex }
        $offset += 134 + $pathBytes + $shellDataSize
        if ($offset -gt $data.Length) { throw 'Truncated DestList entry trailer' }
    })
    if ($entries.Count -ne $entryCount -or @($entries | Where-Object PinIndex -ge 0).Count -ne $pinCount) {
        throw 'DestList header counts did not match its entries'
    }
    [pscustomobject]@{ Version = $version; PinCount = $pinCount; Entries = $entries }
}
