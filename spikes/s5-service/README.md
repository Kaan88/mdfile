# S5 index service

The [result page](../../docs/spikes/s5-index.md) records the Windows benchmark, the unelevated probe and the pending service tests. This Windows-only crate builds `s5-service.exe`, the unelevated `s5-client.exe`, the read-only `s5-probe.exe` and the temporary installer helper `s5-admin.exe`. It uses `windows-sys` 0.61 from windows-rs, the bindings used by Sprawl's MFT reader.

## Unelevated checks

```powershell
cargo build --release
cargo test
.\target\release\s5-probe.exe
.\launch.ps1 -WhatIf
.\launch.ps1 -Uninstall -WhatIf
```

The probe enumerates fixed NTFS volumes by GUID and tests both GUID and drive-letter device paths, plus the root-directory handle. It reads two batches without printing filenames. Each PowerShell preview runs the inline bootstrap unelevated, verifies the source hashes and previews its selected script. The previews leave SCM and the filesystem untouched.

## Installation and ownership

For the S5 run, the owner starts Windows PowerShell with one UAC approval from their regular session. The SID is captured in that regular session, so the script enrolls the right account even if different credentials are used for elevation. Run this only at the approved installation step.

```powershell
& "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -ExecutionPolicy Bypass -File 'C:\Users\kaank\Desktop\mdfile\spikes\s5-service\launch.ps1'
```

The UAC prompt is for Microsoft Windows PowerShell. The launcher hashes every input before requesting approval. The elevated inline bootstrap creates a fresh, atomically ACL-protected directory under Program Files, refuses an existing name or reparse point, copies the inputs and verifies all staged SHA-256 hashes before running a script. The bootstrap binds the native directory call in memory and the verified Rust helper handles SCM calls. The staging directory is removed when the helper finishes. A process already running as the owner can tamper with the launcher or with inputs before hashing. The design protects the interval between hashing and privileged use and assumes a trusted owner session for this single-user spike.

The launcher chooses a fresh `mdfile-s5-spike-<32 hex digits>` name and passes it in the verified bootstrap manifest. It prints `InstallName` on success. The installer creates that directory under both Program Files and ProgramData with SYSTEM/Administrators ACLs. It registers the same demand-start LocalSystem service, `mdfile-s5-spike`, with the quoted path to the new executable and the new data path as its final argument. `-WhatIf` shows the fresh paths for that preview. Each actual install generates its own name.

A reinstall can proceed while older S5 files await reboot deletion. The preflight checks that the service name is free and both new directories are absent. It rejects a pending deletion of the new executable, either new directory or any of their parents. Older directories and queue entries stay in place for Windows to clear at the next reboot. If SCM still marks the service for deletion, wait for the previous process and open service handles to close.

The default drive is C:. In a regular Windows PowerShell session, `.\launch.ps1 -Drives C,D,E` selects all three fixed NTFS drives measured in Phase A. The default idle timeout is 60 seconds and `-IdleSeconds` accepts 5 to 3,600 seconds. SCM limits the service token to `SeChangeNotifyPrivilege`, `SeImpersonatePrivilege`, `SeBackupPrivilege` and `SeManageVolumePrivilege`. [Windows service required privileges](https://learn.microsoft.com/en-us/windows/win32/services/service-changes-for-windows-vista)

The service admits index growth against a 3 GiB private-commit ceiling by default. The owner can set `-MemoryMiB` from 64 to 8,192 at install. The verified launcher passes a custom ceiling in the SCM image command. An over-budget operation names the refused structure in the Application log. A refused replacement leaves the last usable index in service. When the packed search view is refused on initial build, FIND searches the committed map in order.

The local pipe grants SYSTEM, Administrators and the installing account access. Its medium integrity label blocks writes from low-integrity clients. The enrolled account can query **every filename** on the selected drives, including names it normally cannot list. The spike does no per-file permission checks. The installing account has SCM start and status rights. It can request removal through the pipe after the service verifies its SID. [Windows named pipe access rights](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights)

## Phase B from the enrolled, unelevated account

Install on a fresh service and include the drive that hosts the enrolled account's temp directory. The default C: covers the temp volume on this PC. For install verification, match the quoted image and data paths to the launcher's printed `InstallName`. Capture the live token with `status`, then let the service go idle before running `scenario` as the first index client. A status-only session builds and saves no index, so `scenario` can still measure a cold `raw-mft` start. Use `scenario --one-day` for the full 24-hour replay measurement.

```powershell
Set-Location 'C:\Users\kaank\Desktop\mdfile\spikes\s5-service'
try {
    .\target\release\s5-client.exe status
    if ($LASTEXITCODE) { throw 'S5 baseline token status failed.' }
    .\target\release\s5-client.exe wait-idle
    if ($LASTEXITCODE) { throw 'S5 status-only session failed to stop.' }
    .\target\release\s5-client.exe scenario
    if ($LASTEXITCODE) { throw 'S5 scenario failed.' }
    .\target\release\s5-client.exe status
    if ($LASTEXITCODE) { throw 'S5 final token status failed.' }
} finally {
    .\target\release\s5-client.exe uninstall
    if ($LASTEXITCODE) { throw 'S5 self-removal or cleanup verification failed.' }
}
```

The scenario runs these checks.

1. Start the stopped service with `StartService` and time the first pipe query and median of five later queries. Assert `mode=raw-mft` and a non-empty successful `FSCTL_ENUM_USN_DATA` batch on the resolved fixture volume.
2. Compare the results with an independent walk of the temporary directories. Check that the original and 32 hard links, in two directories, have the same full file reference. The number and lengths of these names target MFT extension records.
3. Assert that SCM returns `ERROR_ACCESS_DENIED` for stop, reconfiguration, `DELETE`, `WRITE_DAC` and `WRITE_OWNER`. Open the pipe with the enrolled account, confirm that the same account's restricted token gets `ERROR_ACCESS_DENIED`, then confirm that its ordinary token still works.
4. Wait for idle exit and check SCM reports `STOPPED` and PID 0. While stopped, create a file, rename and remove files, and add and remove hard links. Restart and measure first and later replies again. Check `mode=snapshot+replay`, the journal ID, cursor, replay count, saved bytes and names. Compare the answer with a fresh temp-folder walk.
5. Check changes while the service is running. Save a deliberately out-of-range test cursor to the service's own snapshot and stop. Restart and verify `mode=raw-mft-cursor-invalid` and the fresh-walk result. This exercises recovery without changing the real USN journal.

The scenario tracks the exact names and NTFS file IDs it creates and updates its records after a rename or deletion. Cleanup verifies both directory IDs and opens recorded files relative to the verified directories. Changed or untracked entries stay in place with a cleanup note. [Handle-relative Windows file operations](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile)

If FIND reports `catching_up=yes`, the comparison waits until replay reaches the fixture volume's sampled journal head, then queries again. The first reply and median of five later replies are timed before that wait.

The one-day run leaves the service stopped for a day between offline mutations and restart. Keep it idle during that interval. To time an independent query use `s5-client.exe bench <name>`. `enum`, `restricted` and `wait-idle` are also available separately.

`status` reports the live token and the service process's private commit and peak pagefile usage. The cold and restart query headers include samples at index-ready and first reply. After a successful snapshot save, the stopping process saves its sample beside the protected snapshot. The restarted process prints that sample separately from its own counters. Record the initial and final token reports. The minimal privilege set remains open for PLAN. Measure it with a one-shot diagnostic in M4.

`uninstall` authenticates the caller, disables starts and deregisters the service. It removes the configured private data and queues the running executable and its directory for reboot. The service reports the actual installation name. The client asserts that SCM and that instance's ProgramData directory are gone and lists its queued deletions. Standalone `check-removal` looks for S5 names under the two known roots and in the queue, including older installs. After reboot, the owner can verify cleanup with this read-only command. [Windows reboot deletion queue](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw)

```powershell
& 'C:\Users\kaank\Desktop\mdfile\spikes\s5-service\target\release\s5-client.exe' check-removal --after-reboot
```

A local process can claim the pipe name first, which prevents the service from starting its pipe server. The administrator fallback `launch.ps1 -Uninstall` is available with separate owner approval if necessary. It reads both paths from the SCM image command, disables starts before stopping the service, and treats absent data as already cleaned. If SCM is already gone after a partial removal, pass `-Uninstall -InstallName <name printed by the installer>` to finish cleaning that instance. The helper refuses reparse points or directories with the wrong ACL. It removes remaining protected files when available and completes the ordered reboot queue if the image is busy. Already queued S5 entries remain for Windows to consume at reboot. Add `-WhatIf` to preview the fallback.

## Implementation and limits

The raw boot-sector, extent, fixup and `$MFT` layout helpers in `src/mft.rs` originate in the local read-only `ref/sprawl/crates/sprawl-core/src/mft.rs` at commit `ca0a33f8a9a8c29ec60eafc5af659a3b96a73ed6` (Sprawl declares MIT). The parser preserves hard-link names and UTF-16 units, retains namespaces 0, 1 and 3 and omits DOS-only aliases. It groups extension names by the complete parent/base references and their sequence numbers. Startup records the journal position before the raw scan. Replay validates each cached kernel reply's slot, sequence, FILE header and bounds, leaving its restored stride tails intact. Raw reads require tagged update-sequence words and apply strict fixups. [NTFS file-record API](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-fsctl_get_ntfs_file_record)

The service searches packed, lowercased chunks and formats matching links from the mutable map. It merges packed and changed matches by full file reference and link ordinal within each volume, keeping the same prefix as a fresh scan when the reply is capped. FIND reports head polling, search and formatting times, row bytes, and cursor lag. Initial replay and one-second idle ticks share a budget across the selected volumes. A pass starts at most four journal batches and checks its 250 ms deadline between records. An in-flight read or bounded retries can exceed that deadline. Warm FIND samples the head and returns the committed results with `catching_up=yes` if replay is behind or a rescan is needed. Idle shutdown makes one bounded pass and saves the resulting cursor.

If a live MFT file stays unreadable after two retries, replay logs the file reference to the Windows Application log, hides its old names and commits the rest of the batch. A raw scan also quarantines individual unreadable records and continues. STATUS reports the per-volume lag and number of currently quarantined references. The snapshot preserves the quarantine count across restarts by storing those references without names. A later successful journal update can restore the names or confirm that the reference no longer exists.

The raw MFT is a live disk read. The installed test needs to establish behavior under metadata writeback and on each selected volume. Snapshot operations use a directory handle opened without following the final reparse point. The service verifies the directory owner and protected DACL and holds the directory handle until it stops. Snapshot children are opened, replaced and deleted relative to that handle. It verifies the snapshot SHA-256 before trusting its cursor. The MFT slot count sizes the file, name and byte budgets subject to absolute ceilings. A budget error names the counter and both values. Invalid snapshots trigger a rebuild, and a snapshot commits the names and cursor together through a same-directory replacement. STATUS includes Windows private commit and timing from the last replay pass that read the journal. The genuine wrap and reset cases require normal host activity or a disposable test volume.
