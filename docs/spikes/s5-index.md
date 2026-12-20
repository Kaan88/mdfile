# S5 index service

**Status on 2026-12-14.** Phase A ran on the owner's Windows 11 PC (26H2, build 26300.10248).
The portable benchmark and read-only NTFS probes are complete. The first Phase B run stopped
during journal recovery and the second stopped during snapshot save. The third passed the full
short scenario under the enrolled, unelevated account. Warm replies met 50 ms. Cold start and
snapshot restart took seconds, and live private memory exceeded the production sizing estimate.
SCM and ProgramData are clear, and the after-reboot check on 2026-12-14 confirmed the three
executable and directory pairs are deleted: S5 left nothing behind.

## Windows and Linux at 3,504,228 entries

The Windows PC has an Intel Core i7-14700KF (20 physical cores, 28 logical processors). The
benchmark uses up to 16 search threads. Five runs used 11,233 entries walked from the installed
Windows SDK, copied under synthetic roots (312 copies including a partial copy). The comparison
uses medians of five independent runs, each with five repetitions per query. CPU load sampled around
the runs ranged from 37% to 63%, with 10 Cargo or rustc processes present at the start of each run.
These are sizing measurements. The Linux and Windows runs used different corpora, hit counts,
thread counts and system load, which preclude an OS speed comparison.

| Measurement | Windows | Linux |
|---|---:|---:|
| Name substring `readme` | 8.8 ms, 2,184 hits | 7–28 ms across the Linux name and field-query group |
| Name substring `zzzqqq` (no hits) | 5.5 ms | 21 ms |
| `regex:^lib.*\.a$` | 22.4 ms, 0 hits | 51 ms |
| Path `\include\ *.h` | 44.5 ms, 1,143,792 hits | 93 ms, 191,369 hits |
| Sort the path hits by size | 116.6 ms | 7 ms |
| Build `CompactIndex` from tree | 319 ms | about 500 ms |
| Heap occupied by the index | 178.10 MB (50.8 B/item) | 147 MB (41.9 B/item) |
| Flat-array file | 164.93 MB (47.1 B/item) | 137 MB (39.1 B/item) |
| Write and warm readback | 429 ms / 51 ms | 350 ms / 70 ms |

All four Windows query-scan medians were under 50 ms. Sorting the Windows path results took
another 116.6 ms. The Windows names averaged 22.1 bytes (Linux about 14), and both corpora were
ASCII. The portable harness gained Windows walking, exact index sizing via `S5_ITEMS`, and the
Windows-only `windows-sys` dependency. The UTC shim in `query.rs` stays compiled out on Windows.
The native Windows date code and formerly failing Windows-path tests passed. `cargo test` reported
61 passed and one ignored in `spikes/s5-index-portable/`.

## Unelevated NTFS probes

The process had a medium-integrity unelevated token. `s5-probe.exe` enumerated C:, D:, and E: as
fixed NTFS volumes. F: is exFAT. On each NTFS volume, GUID and `\\.\X:` device paths behaved alike.

| Operation | Volume device, access 0 | Volume device, GENERIC_READ | Root-directory handle with backup semantics |
|---|---|---|---|
| Open handle | Opened | `ERROR_ACCESS_DENIED` (5) opening with `GENERIC_READ` | Opened with access 0, `FILE_READ_ATTRIBUTES`, and `GENERIC_READ` |
| `FSCTL_QUERY_USN_JOURNAL` | `ERROR_INVALID_FUNCTION` (1) | Open denied | Returned journal ID and cursors at all three access levels |
| `FSCTL_READ_UNPRIVILEGED_USN_JOURNAL` | `ERROR_INVALID_FUNCTION` (1) | Open denied | Returned records and resumed from a saved USN at all three access levels |
| `FSCTL_ENUM_USN_DATA` | `ERROR_INVALID_FUNCTION` (1) | Open denied | — |

Each of the nine directory-handle combinations returned 3,276 V3 records in its first sampled
batch. Every record had nonzero file and parent IDs that fit in 64 bits, and a reason mask was
present. There were **zero filenames** in each batch. Reopening the directory and resubmitting the
saved starting cursor produced the same record prefix. Continuing from the returned cursor gave
the next batch. This supports detecting changes by ID from an unelevated directory handle. Updating
names from that stream alone would require a separate way to resolve IDs to the current names.

## Service design and pre-install checks

[`spikes/s5-service/`](../../spikes/s5-service/README.md) contains the service, probe, client and
PowerShell scripts. The raw MFT layout helpers come from the local Sprawl checkout at
`ca0a33f8a9a8c29ec60eafc5af659a3b96a73ed6`. The service retains hard-link names in namespaces 0,
1 and 3 and drops DOS-only namespace 2. Its snapshots hold the names and USN cursor together. Replay re-reads
live records by file reference. The spike uses heap storage and a bounded name-only query protocol.

The unelevated launcher puts expected SHA-256 hashes for all installer inputs on the elevated
command line. The inline bootstrap creates fresh staging in Program Files with an atomic
SYSTEM/Administrators ACL, hashes the copies, and starts the installer only after all checks pass.
It uses a native Windows call and a verified Rust helper, so the elevated path needs no C# compiler.
A process already running as the owner can alter the unelevated launcher or inputs before hashing.
The spike assumes a trusted owner session. SCM removes privileges outside the required list of
`SeChangeNotifyPrivilege`, `SeImpersonatePrivilege`, `SeBackupPrivilege` and `SeManageVolumePrivilege`.
The process still runs as LocalSystem. The Phase B runbook brackets `scenario` with read-only
token reports. The baseline status-only session idles out with no saved index, so the first
scenario query exercises the cold raw-MFT path.

**Open item for PLAN.** The minimal privilege set was not measured in S5. Measure it with a
one-shot diagnostic in M4.

Snapshot operations use a leased directory handle verified as a plain private directory with a
protected SYSTEM/Administrators ACL. The service fails startup and logs if the directory is
missing or unsafe. Every snapshot read, atomic replacement and deletion is relative to that
handle. A SHA-256 trailer must match before decoding any names or journal cursor. The decoder
checks limits of 512 MiB on disk, 8 million file records, 12 million names and 1 GiB of estimated
decoded allocations. Failed validation rebuilds from the MFT.

`cargo build --release` and `cargo test` ran in both crates using the owner's configured Cargo
directories. The portable crate had 61 passing tests and one ignored. All 14 service and client tests
passed. They cover USN decoding and cursor validity, filename namespaces, snapshot limits and
SHA-256 validation, handle-relative operations, fallback with absent and unsafe directories,
filtered reboot entries, live-token enumeration, assertion of a real enumeration batch, and fixture
cleanup that preserves untracked files and replaced entries.
`launch.ps1 -WhatIf` and `launch.ps1 -Uninstall -WhatIf` each ran the inline bootstrap
and their respective script preview unelevated in Windows PowerShell. A separate unelevated temp
fixture used the same inline staging functions with a test ACL for the current account. It verified
atomic ACL creation, existing-name refusal and SHA-256 rejection of a modified copy. SCM, both
installation folders and any new Program Files staging folders remained absent after the previews.
The read-only cleanup command confirmed the absence of S5 pending deletions before installation.

## Phase B on the owner's PC

SCM showed `mdfile-s5-spike` registered, stopped and configured as an own-process, demand-start
LocalSystem service. The stored image command was
`"C:\Program Files\mdfile-s5-spike\s5-service.exe" <owner SID> C 60 "C:\ProgramData\mdfile-s5-spike"`.
The enrolled SID matched the current account exactly. C: also held the fixture temp directory.
The configured privilege list contained the four entries above. The test client ran at medium
integrity with the Administrators group disabled for access grants.

Both installed directories were real directories and the owner's unelevated token was denied
directory listing, file and subdirectory creation, child deletion, deletion, descriptor read,
DACL write, and owner write on each. That verified their effective restrictions for the
enrolled account. Direct reads of the directory and SCM security descriptors returned access
denied under the same token. The service validates the data directory's owner and DACL on startup
and the binary directory's owner and DACL before removing its private data. [Windows service access rights](https://learn.microsoft.com/en-us/windows/win32/services/service-security-and-access-rights), [Windows object security descriptor access](https://learn.microsoft.com/en-us/windows/win32/api/aclapi/nf-aclapi-getsecurityinfo)

The initial `status` succeeded, confirming pipe access for the enrolled owner. The live token
had `SeChangeNotifyPrivilege` and `SeImpersonatePrivilege` enabled and `SeBackupPrivilege` and
`SeManageVolumePrivilege` present but disabled. The run sampled machine-wide processor usage
with `GetSystemTimes` approximately every 250 ms around the timed steps. The concurrent
`sprawl-next` jobs ran on the same machine. These timings are under load.

### Results

| Check | Observed result | CPU load around the step |
|---|---|---|
| Initial `status` | Passed. Owner pipe reply and live token in about 81 ms wall clock. | 15.7% mean, 15.0–16.4% |
| Status-only `wait-idle` | Passed. SCM reported `STOPPED` and PID 0 after 59.8 s without queries. | 9.8% mean, 3.4–52.8% |
| SCM access checks | Passed. Win32 error 5 for stop, change configuration, `DELETE`, `WRITE_DAC` and `WRITE_OWNER`. | Before the first query, within the scenario window |
| First cold query on C: | Passed. `StartService` through first reply took 5,479.09 ms and returned 35 hits. The reply reported 928.81 ms for the name search and 0.00 ms for the follow-up refresh. The standalone raw-MFT `startup_ms` was unreported because the scenario failed before reaching its mode check. | 11.0% mean, 6.2–17.9% |
| Later queries | Failed. A request in the five-query series returned `ERR journal invalidated during both MFT scans`, about 15.2 s after the first reply. The client exited 1 before reporting a median. The error establishes that both rebuild attempts failed to reconcile with the journal. The run did not identify the underlying cause. | Scenario window 14.0% mean, 5.6–92.9%. No separate load summary for the failed series. |
| `uninstall` in `finally` | The service accepted the removal request, removed its data and registration, and queued the executable and directory. The client then exited 1 during cleanup verification, as detailed below. | 10.6% mean, 5.0–16.0% |

The scenario stopped before the cold `STATUS` assertion, privileged `FSCTL_ENUM_USN_DATA`,
hard-link ID and fresh-walk comparisons, restricted-token pipe denial, and the data-bearing idle
exit. The run did not measure saved snapshot bytes per name, offline or live fixture replay,
expired-cursor rebuild, or the final `status` token. The 24-hour variant and the post-reboot
check were not run. The test did not change or force a real journal wrap or reset.

### Removal and pending reboot

The unelevated client ran `uninstall` in `finally` after the scenario failed. The service's success
reply followed its protected binary-directory ACL check, data deletion and queueing. A separate
SCM query returned 1060. `%ProgramData%\mdfile-s5-spike` was absent and no S5 staging directory
remained. `%ProgramFiles%\mdfile-s5-spike` was present and the owner could not directly inspect the
executable. A read-only check of the raw `PendingFileRenameOperations` pairs found these two S5
sources in order, both with empty destinations:

```text
*1\??\C:\Program Files\mdfile-s5-spike\s5-service.exe
*1\??\C:\Program Files\mdfile-s5-spike
```

The Phase B client recognized `\??\` and `\\?\` prefixes. The additional `*1` marker hid both
entries from its filter, so `uninstall` and the immediate `check-removal` returned 1 when the
client tried to inspect the protected executable. The fixed client recognizes the `*1` marked
delete entries and reports their original registry paths using the ordered queue and directory
state. The installation guard recognizes those entries too. The rebuilt client passed
`check-removal` against the real queue without opening the executable. The owner can verify
cleanup after the next reboot with `s5-client.exe check-removal --after-reboot` from the release
directory. [Windows reboot deletion queue](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw)

### Journal failure follow-up

In the Phase B build, `VolumeIndex::refresh` tried incremental replay. If replay returned `None`,
it tried two raw MFT rebuilds. Each rebuild captured `NextUsn` before scanning. It emitted the
observed error only when replay returned `None` on both attempts. That result represented several
conditions: a changed journal ID, a cursor before `max(FirstUsn, LowestValidUsn)` or ahead of
`NextUsn`, journal-related FSCTL errors, more than 250,000 distinct changed references, or an
`InvalidData` error while rereading an individual live MFT record. After replay it also rechecked
the history at the sampled end cursor. The client captured the aggregate error. The Application
log search had no matching entry that identified the subcondition. A higher `NextUsn` on its own
passed the old range check. The deliberately expired cursor and the scenario's offline mutations
occur after the failed query series, so they could not have caused this failure. Initial fixture
creation had finished before the cold start.

An unelevated 12-second `FSCTL_QUERY_USN_JOURNAL` sample used an access-zero C:\ root-directory
handle. With normal writes in progress, the ID remained `0x1db9f798cef3479`, `FirstUsn` remained
174036418560 and `LowestValidUsn` remained 81686233088. `NextUsn` advanced from 174073333144 to
174073389160 by 56,016 bytes and the saved starting cursor stayed readable. This observed
ordinary advancement. It did not reproduce the Phase B failure or exercise privileged live-file
reconciliation. [Windows journal fields](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ns-winioctl-usn_journal_data_v1), [Journal retention and read errors](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ns-winioctl-read_usn_journal_data_v1)

The fix keeps the pre-scan `NextUsn` and bounds replay at the head sampled after the scan.
Activity beyond the sampled head stays for the next pass. Replay requests a rescan for a
changed ID or an unread cursor past the retention floor, including an explicit
`ERROR_JOURNAL_ENTRY_DELETED`.

The review follow-up caps FIND replay at 250 ms or four batches across the requested volumes,
including startup replay. It checkpoints a partial batch at the first unread USN. FIND returns
the current results with `catching_up` and `cursor_lag_bytes` measured against the sampled heads.
An idle tick or the next FIND resumes from the committed cursor. The deadline is cooperative
between records, so in-flight disk reads and bounded per-record retries may run past it. Cold
and recovery raw scans and name matching are outside this budget.

Replay retries a live file-reference read twice. If it still fails, replay logs the reference
and USN, quarantines the reference by hiding its names and commits the other updates. A raw scan
likewise continues after an unreadable individual MFT record. STATUS reports the current
quarantine count per volume. A later verified journal update can restore the names or remove
the reference. Snapshots preserve quarantined references without names, and the protected
directory handle and snapshot size and integrity checks remain in use.

**Open for M4 (review, 2026-12-13, not fixed in the spike):** a reference quarantined after a
transient read failure stays hidden until another USN event touches it or a full rebuild runs,
even when the failure has cleared and `catching_up=no`. The product index needs a bounded retry
pass over quarantined references, including when journal lag is zero
(`spikes/s5-service/src/index.rs:396`, `snapshot.rs:128`).

The regression tests simulate 270,000 distinct changed references during a scan, a moving head,
a deadline in the middle of a batch, a recoverable record race, a persistent record error and
genuine journal loss. They also verify that quarantine survives a snapshot round trip. Both
release builds passed. The service and client suite passed 22 tests, and the portable suite
passed 61 with one ignored. Both `-WhatIf` previews passed under the unelevated account. The
removal check confirmed SCM and ProgramData were absent and listed the two existing reboot
deletions for the protected executable and its directory. An installed retest of the replay
budget and quarantine is still pending.

### Reinstall before reboot

The verified launcher now chooses a new `mdfile-s5-spike-<32 hex digits>` directory name for
Program Files and ProgramData and keeps `mdfile-s5-spike` as the SCM service name. Preflight
checks the new paths and their parents for queued deletions and refuses existing targets.
The first install's two queue entries and old binary directory stay for Windows to clear at
the next reboot. Service removal uses its own configured paths. The fallback reads the
registered SCM image command, or uses the installer-reported name to resume partial cleanup
after deregistration. Standalone cleanup verification discovers the S5 paths under both
known roots and in the queue.

Both release builds passed. The service and client suite passed 24 tests, and the portable
suite passed 61 with one ignored. The install preview accepted new Program Files and
ProgramData targets with the two original entries still queued. The default and named
uninstall previews passed. A read-only removal check reported SCM and ProgramData absent
and the old binary directory present. The registry queue matched its pre-preview value.
The owner then used the same launcher command and approved the UAC prompt. The second install
and its self-removal both worked before reboot.

## Phase B rerun on 2026-12-13

SCM showed `mdfile-s5-spike` stopped with PID 0, own-process type 16, demand start (3) and
LocalSystem. The registered image command matched the install name `mdfile-s5-spike-a503dd8db4dc41f08687668542b07fe7`.
It had the quoted image path under Program Files, the owner's exact SID, drive C:, a 60-second
idle timeout and the quoted ProgramData path with the same suffix. The fixture was on C:.
The owner token had medium integrity and Administrators membership was deny-only. Both new
directories were plain directories. Win32 5 denied the owner's file and directory creation,
listing, child deletion, deletion, security-descriptor read, DACL write and owner write.
Startup and self-removal also passed the service's protected-directory validation.

The unelevated client was rebuilt to print each timed query's header. Its three tests passed.
The installed service binary was the one launched by the owner. Machine-wide CPU load came
from `GetSystemTimes`, sampled about every 250 ms during longer steps and once across each
short step. At the start of the scenario there were two Cargo and two rustc processes. There
were three of each at token capture and removal. The full scenario averaged 24.3% CPU
(10.4–76.5%). Treat timings as measurements under this load.

| Check | Observed result | CPU load around the step |
|---|---|---|
| Initial `status` and owner pipe access | Passed in 126 ms wall time. `SeChangeNotifyPrivilege` and `SeImpersonatePrivilege` enabled. `SeBackupPrivilege` and `SeManageVolumePrivilege` present and disabled. | 71.3% across the step |
| Status-only `wait-idle` | Passed. SCM reported `STOPPED` and PID 0 after 60.1 s. | 43.7% mean (14.5–95.2%) |
| SCM access checks | Passed. Win32 5 for stop, reconfiguration, `DELETE`, `WRITE_DAC` and `WRITE_OWNER`. | At the start of the scenario window |
| Cold raw-MFT and first query | Passed. C: reported `mode=raw-mft`, `startup_ms=5519` and 6,060,295 names across 5,896,778 visible files at the subsequent status check. First reply took 6,600.96 ms, returned 35 hits, and reported `catching_up=yes` with 55,400 bytes of cursor lag. The name search took 1,048.34 ms. | 25.1% mean (19.7–35.7%) |
| Five later queries | Passed. Median 1,193.58 ms (1,112.16–1,339.06 ms). Queries 1–3 and 5 reported `catching_up=no` and zero lag. Query 4 reported `catching_up=yes` and 4,720 bytes of lag. Every reply returned 35 hits. | 22.8% mean (16.5–29.7%) |
| Privileged ENUM, fresh walk and hard links | Passed. C: returned 2,494 ENUM rows, next FRN 2,574. The 34 fixture file names matched the fresh walk. The original and all 32 hard links shared one full file ID, and the aliases reported a different parent. | 25.3% mean (17.3–29.6%) across cold STATUS through the restricted-token check |
| Restricted-token pipe denial | Passed with Win32 5. Ordinary owner access worked before and after. | Same window as ENUM |
| Quarantine | Cold `STATUS` reported 59 quarantined references and zero lag. The Application log recorded 88 distinct quarantined references during the run, across 37 MFT slots. Each logged `in-use FILE record has invalid update sequence` during replay. | Across the scenario window |
| Indexed idle exit and snapshot | Failed after 63.6 s. SCM reported Win32 13, `ERROR_INVALID_DATA`. Application logged `snapshot size or name-count limit`. Saved snapshot size and bytes per name were unmeasured. | 24.4% mean (10.4–76.5%) |
| `uninstall` in `finally` | Passed in 153 ms. Standalone removal check passed in 54 ms, and an independent SCM query returned 1060. | 52.9% across uninstall, 48.2% across the removal check |

The failing branch was the idle snapshot save in `s5-service.rs`. The encoder's guard in
`snapshot.rs` combines the encoded-size, estimated decoded-size and name-count limits into one
error. At the observed counts, the estimate charges 856,990,512 bytes before UTF-16 name data.
It reaches the 1 GiB decoded cap at an average of about 17.9 UTF-16 code units per name, when
the encoded file would still be about 327 MiB against the 512 MiB cap. The observed 6.06 million
names were below the 12 million name cap. The decoded-size limit is the likely trigger. The error
logged neither the exact counter nor the per-name average at save time. The quarantine events
report the record-reader validation failure, independently of the snapshot-save error.

The indexed idle check failed before the client made the offline fixture mutations. Offline
snapshot replay, live fixture replay, the expired-cursor rebuild and the final standalone
`status` were skipped. The scenario's cold `STATUS` showed the same privileges as the initial
standalone `status`. The 24-hour variant, genuine journal wrap or reset, and post-reboot check
were unrun. The minimal working privilege set remains open for a one-shot diagnostic in M4.

SCM, both installations' ProgramData directories and S5 staging directories were absent.
Only the two protected binary directories and their queued executables remain for the next reboot. The original entries
remain, and the two new entries use the suffixed directory.

```text
*1\??\C:\Program Files\mdfile-s5-spike\s5-service.exe
*1\??\C:\Program Files\mdfile-s5-spike
*1\??\C:\Program Files\mdfile-s5-spike-a503dd8db4dc41f08687668542b07fe7\s5-service.exe
*1\??\C:\Program Files\mdfile-s5-spike-a503dd8db4dc41f08687668542b07fe7
```

### Diagnoses and unelevated verification after the rerun

**Warm query time.** The five warm requests had a 1,193.58 ms wall median. The median
of the old server's `refresh_ms` was 122.58 ms (49.34–259.67 ms), including journal reads,
MFT record reconciliation, retries and application. The 250 ms replay budget was cooperative.
Median `scan_ms` was 1,038.99 ms (1,014.18–1,047.50 ms), including row formatting. For
each request, subtracting both server counters from client wall time left a median 32.17 ms
(27.58–35.45 ms) covering the SCM status call, pipe connect and polling, transfer, acknowledgement
and client copying. The original run did not time those pieces separately. The fixture source
and wire format imply about 3.4–3.5 kB for the 35 rows plus a short reply header. The actual
fixture prefix and response byte length were unrecorded. A later unelevated C: root probe read
and decoded 3,276 retained V3 records per batch in 0.121–0.181 ms. That probe used the
unprivileged control and returned empty names, so it does not time the installed replay path.
[Client timing](../../spikes/s5-service/src/bin/s5-client.rs#L71),
[Pipe polling](../../spikes/s5-service/src/pipe.rs#L111),
[Read-only probe](../../spikes/s5-service/src/bin/s5-probe.rs)

The spike originally walked the service's `BTreeMap` on one thread, checked UTF-16 names
character by character, and lowercased and allocated Unicode strings during each query. It
never constructed a whole new name table during a query and did not use the portable
`CompactIndex` or its parallel search. The 5–9 ms portable Windows numbers came from that
compact representation on a synthetic 3.5-million-item corpus. The service now packs
lowercased names into contiguous chunks, uses SIMD substring search across up to eight
workers, and searches a small set of changed references against the current map. The map
remains the source for original names and hard-link metadata. Warm FIND samples the journal
head and serves the current index. One-second idle ticks perform bounded replay. A fixture
comparison waits for its sampled head so continuous unrelated writes cannot prevent it
from finishing. FIND now reports head polling, search, formatting and row bytes separately.
The client prints full reply bytes, and STATUS shows read/decode time and total time for the
last replay pass with work. [Warm query path](../../spikes/s5-service/src/bin/s5-service.rs),
[Packed search](../../spikes/s5-service/src/search.rs),
[Portable search](../../spikes/s5-index-portable/src/core/compact.rs)

**MFT quarantines.** All 88 run-two update-sequence events came from live replay, over
37 distinct slots. None came from the raw scan. One slot, `0x512cd4`, appeared with
sequences `0x4d` through `0x51` in ascending USN order within about 16.4 kB of journal
movement. That evidence supports slot reuse. The prior code rejected a nearest-lower
FSCTL result by slot, but only checked the returned FILE header's sequence *after* parsing
and restoring the record. It could therefore quarantine obsolete references when parsing
the current occupant. The live decoder also required restored stride tails to equal their
copies from the last disk write. It could reject a cached record whose tails had changed
since that write. The fix checks the header sequence first, keeps lower-slot rejection, and
validates raw records and cached replies separately. Raw records still require all protection
words. The pre-run-three review removed the cached tail heuristic. Cached replies are checked
by slot, sequence, FILE magic, allocated size and attribute bounds. Extension reads still
check both the full extension reference and its base reference.

The unelevated C: root reported 512 bytes per sector, 1,024-byte FILE records and 6,273,024
MFT slots. NTFS v3 specifies a 512-byte USA stride even for larger storage sectors. Synthetic
1,024- and 4,096-byte records verify strict raw fixups and show that a cached data word can
equal the USA tag without being rejected or overwritten. A regression uses the logged slot
and generations to prove that old references
are rejected before parsing. The unelevated file-record FSCTL was denied with Win32 5 on
C:'s root, raw volume read access was denied, and the old USNs were below the journal's
retention floor by the follow-up. The run did not capture raw bytes for the affected slots.
The absence of raw-scan quarantine events cannot establish that all replay references
were observed as valid by the raw scan or identify the cause of every quarantine.
[FILE validation and FSCTL reply checks](../../spikes/s5-service/src/mft.rs),
[NTFS multi-sector header](https://learn.microsoft.com/en-us/windows/win32/devnotes/multi-sector-header),
[FSCTL record selection](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-fsctl_get_ntfs_file_record)

**Snapshot wall and memory.** The idle save failed through the encoder's shared error.
With 5,896,837 references including quarantine and 6,060,295 names, the estimate would
reach 1 GiB at about 17.9 UTF-16 units per name. At that point, the encoded size would be
approximately 327 MiB and the name count below 12 million. The decoded cap would therefore
bind first at those counts. The revised limits use the current MFT slot count with 12.5%
growth headroom plus 65,536 slots, up to two names per budgeted slot. At the measured C:
size, the limits are 7,122,688 file references, 14,245,376 names, 911,704,064 encoded bytes
and 2,051,334,144 estimated decoded bytes. Absolute ceilings are 20 million files, 32 million
names, 2 GiB encoded and at most 6 GiB estimated decoded. Each limit reports its own name,
observed value and bound. The protected-directory checks, checksum before decode, and
same-directory snapshot replacement still apply.
[Snapshot budget and benchmark](../../spikes/s5-service/src/snapshot.rs),
[Volume-derived limits](../../spikes/s5-service/src/index.rs)

The opt-in release benchmark exercised the service's actual data structures and encoder
in an unelevated test process. It used six million 35-unit ASCII names with one name per
file, 35 matches, and no SCM, pipe transfer or USN replay. Five iterations gave a 325.52 ms
median for the old search loop and 7.47 ms for the packed search (5.59–9.41 ms).
The packed view took 422 ms to build. Encoding took 774 ms in memory and produced
546,000,084 bytes, or 91.0 bytes per name. Windows private commit was 1.215 GB with the
file/link map, 1.562 GB with its search view, and 2.109 GB while retaining the synthetic
encoded buffer. Production encoding writes through a bounded buffer to disk, so the
in-memory output buffer is a benchmark cost. The service now reports its live private
commit in STATUS. That live measurement was unavailable in run two. The map plus packed
view uses roughly 260 MB private per million synthetic names, about 5.2 times PLAN's
50 MB per million file-backed sizing estimate. The snapshot is about 1.8 times PLAN's
on-disk estimate. The packed view addresses search latency while retaining the prototype's
expensive mutable map. [PLAN memory budget](../PLAN.md#55-search-the-walk-by-default-an-optional-on-demand-index-service)

Both release builds and both installer previews passed. The service and client suite passed
28 tests, and the six-million-name benchmark passed separately. The portable suite passed
61 tests with one benchmark ignored. SCM and ProgramData were still absent and the four
existing S5 reboot entries were still present.

A third owner-approved install is worthwhile to measure warm first-reply latency including
pipe overhead and to validate the live FILE reply handling and quarantine rate while slots
are reused. It can also verify indexed idle save and restart, snapshot bytes per name and
live private commit, offline and live fixture replay, expired-cursor recovery, and self-removal.
The synthetic benchmark establishes neither the live 50 ms first-reply target under load nor
the production memory target.

### Pre-run-three review fixes

Capped FIND replies merge the packed matches and replay overlay by full file reference
and link ordinal within each volume. A test compares capped replies against a direct scan
after low-reference additions, changes and deletions. Cached FILE replies now leave restored
tails intact, including when a data word coincides with the tag. Raw reads retain strict fixups.

The spike now has a live-memory admission ceiling of 3 GiB by default, configurable at install
with `-MemoryMiB`. Major growth paths check process private commit plus estimated allocation
headroom, with existing indexes included. If replay refuses a batch, the previous committed
cursor and names stay usable. A failed replacement keeps the old view. If the cold map fits
and its packed view does not, the service searches the map directly. These checks guard the
major index allocations while allowing the service to keep answering. They use estimated
allocation headroom and sampled Windows counters, so they do not enforce an OS-wide commit cap.

STATUS reports private commit and peak pagefile usage. The scenario records index-ready and
first-reply samples at cold start and restart, and recovers the previous process's post-save
sample from the matched protected snapshot sidecar. The live ceiling behavior and measurements
await the third installed run. **PLAN item for M4** — aggregate live-memory budget across
multiple volumes, decoded and mapped data, search views, rebuilds and transient buffers.

Both release builds and both `-WhatIf` previews passed. The service and client suite passed
31 tests and the portable suite passed 61 with its benchmark ignored. The separate synthetic
six-million-name benchmark passed with 1.54 GB of private commit for the map and search view,
4.03 ms median packed search, and 91 bytes per encoded name. No service was installed.

## Third Phase B run on 2026-12-14

The owner installed `mdfile-s5-spike-1336de80ce844aba9609712f06a56437` without rebooting.
SCM reported `mdfile-s5-spike` as stopped with PID 0, own-process type 16, demand start (3)
and LocalSystem. The registered command matched the quoted image and data paths, enrolled
owner SID, drive C: and 60-second timeout. The client used the enrolled medium-integrity
token with Administrators membership marked deny-only. Both install directories were plain
directories. Open tests returned Win32 5 for listing, file and subdirectory creation, child
deletion, deletion, security-descriptor reads, DACL writes and owner writes. Baseline STATUS
confirmed a 3,221,225,472-byte (3 GiB) admission ceiling and the expected four privileges.

CPU figures are machine-wide samples from `GetSystemTimes`, taken about every 250 ms
during longer steps and once across short standalone steps. Short scenario phases use
the adjacent samples. Five Cargo and four rustc processes were present at scenario start.
The target is measured from the client's request through receipt of the full reply,
including its first rows. A cold or restart reply includes startup and building the packed
view. Each warm reply carries the current journal lag.

| Check | Observed result | CPU load |
|---|---|---|
| Baseline STATUS | Passed in 130 ms. Owner pipe access worked. `SeChangeNotifyPrivilege` and `SeImpersonatePrivilege` were enabled. `SeBackupPrivilege` and `SeManageVolumePrivilege` were present and disabled. | 44.3% |
| Status-only idle exit | Passed. SCM reported STOPPED and PID 0 after 60.1 s. | 42.8% mean (19.0–71.2%) |
| Cold raw MFT and first reply | Passed the cold-mode assertion. Startup was 5,593 ms. The first full reply took 7,064.90 ms, included 35 hits and 3,505 row bytes, and reported `catching_up=no`, zero lag. The first search phase, including packed-view build, took 1,429.32 ms. | 48.3% mean (27.4–63.7%) |
| Five warm queries after cold start | All under 50 ms. Median 31.05 ms (30.97–41.54 ms), with 3.92–4.40 ms in search and 0.04 ms in formatting. All returned 35 hits while `catching_up=yes`. Lag in order was 192, 592, 968, 1,344 and 1,536 bytes. | 44.9% mean (44.6–45.1%) |
| Privileged ENUM, hard links and access | Passed. ENUM returned 2,492 rows and next FRN 2,572. All 34 fixture file names matched a fresh walk. The original and 32 hard links shared one full ID across two parents. SCM denied stop, reconfiguration, DELETE, WRITE_DAC and WRITE_OWNER with Win32 5. The pipe denied the restricted token with Win32 5, and the ordinary enrolled token worked before and after. | 48.5% mean (45.1–51.1%) around ENUM, links and pipe checks. SCM checks ran before the first query. |
| Indexed idle exit and save | Passed. SCM reported STOPPED and PID 0 after 63.8 s with a successful exit. Restart read the saved snapshot of 373,626,754 bytes (356.32 MiB) for 6,151,141 names, or **60.74 bytes per name**. | 25.7% mean (9.4–60.9%) across idle wait and save |
| Snapshot restart and offline USN replay | Passed. `snapshot+replay` startup took 2,285 ms and replayed 111 references during startup. First full reply took 2,696.54 ms with `catching_up=yes`, 712 bytes lag and 35 hits. The index matched the fresh walk of 34 fixture file names after reaching the sampled head. | 31.2% mean (24.5–38.8%) through first reply and 45.2% (32.1–52.2%) around the comparison |
| Five warm queries after restart | All under 50 ms. Median 31.03 ms (30.68–41.57 ms). First warm query reported zero lag and `catching_up=no`. The next four reported 384, 576, 976 and 1,168 bytes of lag and `catching_up=yes`. All returned 35 hits. | 31.1% mean (30.0–32.1%) |
| Live USN replay | Passed. The first reply took 30.94 ms and reported `catching_up=yes`, 2,088 bytes lag and 35 hits. After catch-up, 33 fixture file names matched the fresh walk. The comparison took about 0.94 s from the query marker. | 47.3% near the first reply, 44.2% mean (31.9–55.3%) through the comparison |
| Expired-cursor rescan | Passed. The synthetic expired cursor was saved and SCM reported STOPPED and PID 0 after 1.3 s in the subsequent wait. Restart reported `raw-mft-cursor-invalid`, startup 7,538 ms and first reply 8,888.87 ms. The reply had 34 hits, `catching_up=no` and zero lag. The 33 fixture file names matched the fresh walk. | 20.9% mean near the forced save, 34.6% during the stop wait and 25.9% (18.5–44.4%) for restart |
| Quarantine and final STATUS | Zero quarantines at cold STATUS, snapshot restart, expired-cursor rebuild and final STATUS. The Application log had zero matching S5 events for the run window. Final standalone STATUS took 303 ms and reported the same four privileges and enabled states as baseline. | 28.5% mean (9.4–63.7%) across the scenario, 29.0% for final STATUS |
| Removal | Passed in `finally` in 2,074 ms. The standalone check passed in 58 ms. Independent SCM query returned Win32 1060, and the new data directory was absent. | 31.1% mean (23.5–41.8%) for uninstall, 26.7% for the removal check |

The fixture search also matches the fixture's directory name. Fresh-walk counts are for files
in the two fixture directories. The 50 ms target held for warm replies in this workload.
Cold start, snapshot restart and expired-cursor recovery exceeded 50 ms because they build
or load the index and construct the packed name view before returning results.

| Memory sample | Private commit / peak pagefile (GiB) | Private / peak MB per million names | Share of 3 GiB (private / peak) |
|---|---:|---:|---:|
| Cold index-ready | 1.532 / 1.540 | 267.4 / 268.8 | 51.1% / 51.3% |
| Cold first reply | 1.771 / 1.774 | 309.1 / 309.7 | 59.0% / 59.1% |
| After indexed snapshot save | 1.771 / 1.774 | 309.1 / 309.7 | 59.0% / 59.1% |
| Snapshot restart index-ready | 1.529 / 1.530 | 266.9 / 267.0 | 51.0% / 51.0% |
| Snapshot restart first reply | 1.768 / 1.770 | 308.6 / 309.0 | 58.9% / 59.0% |
| Expired-cursor rebuild index-ready | 1.550 / 1.559 | 270.5 / 272.1 | 51.7% / 52.0% |
| Expired-cursor rebuild first reply and final STATUS | 1.790 / 1.793 | 312.4 / 312.9 | 59.7% / 59.8% |

Per-million figures use the nearest recorded name count for each phase (6,151,118 cold,
6,151,141 saved, 6,151,150 after snapshot restart and 6,151,215 after rebuild). The
status-only process used 1.50 MiB private and peak. No admission refusal occurred.
The roughly 309 MB private per million names at first reply is about 6.2 times PLAN's
50 MB per million file-backed sizing estimate. The snapshot uses about 1.21 times the
on-disk estimate.

The README's short run finished with exit 0 throughout. The 24-hour variant, genuine
journal reset or wrap, deliberate live-memory ceiling refusal, and post-reboot cleanup
check were unrun. Only the original three Program Files installation directories
remain. All three ProgramData directories and staging directories were absent.
The four prior reboot entries were preserved and the two new entries were appended.
All six have empty destinations.

```text
*1\??\C:\Program Files\mdfile-s5-spike\s5-service.exe
*1\??\C:\Program Files\mdfile-s5-spike
*1\??\C:\Program Files\mdfile-s5-spike-a503dd8db4dc41f08687668542b07fe7\s5-service.exe
*1\??\C:\Program Files\mdfile-s5-spike-a503dd8db4dc41f08687668542b07fe7
*1\??\C:\Program Files\mdfile-s5-spike-1336de80ce844aba9609712f06a56437\s5-service.exe
*1\??\C:\Program Files\mdfile-s5-spike-1336de80ce844aba9609712f06a56437
```

## Original Linux run on 2026-12-12

Code in `spikes/s5-index-portable/` was run with `TZ=UTC cargo test --release --lib` and
`TZ=UTC S5_COPIES=17 cargo run --release -- /` on a four-core cloud machine.

1. **A trial of PLAN §5.5's "mdindex-query / mdindex-core" move.** `sprawl-core` (Kaan88/sprawl
   at `a1a3655`) does not build off Windows: `local.rs`, `identity.rs` and `lib.rs` use
   `std::os::windows`. So `query.rs`, `kinds.rs`, `compact.rs`, `search.rs` and `filter.rs` were
   copied into the spike (their hashes as copied are in `COPIED.sha256`) with a 150-line shim of
   `lib.rs`'s `Tree`, `Node`, `attr`, `path_of` and `compute_totals`.
2. **Sprawl's own tests** of those five modules, on Linux.
3. **A benchmark**: the machine's root file system walked into Sprawl's `Tree` (206,131 items,
   names 14 bytes on average, all ASCII), then copied 17 times side by side to reach **3,504,228
   items**, the size of a well-used PC. `CompactIndex::build`, eight queries (median of 5), a
   sort, and the index written as flat arrays and read back. 4 cores, so the search used 4
   threads (Sprawl uses up to 16).

## What it shows

**Portability.** Only one thing in the five modules is Windows-only: `query.rs`'s two local-time
functions (`local_midnight`, `local_day`), which call Win32's time-zone conversions for `dm:today`
and the like. The spike replaced them off Windows with UTC (the file's only edit, marked "SPIKE S5
CHANGE"); the real crate needs a portable local-time source. Then 56 of Sprawl's 61 tests pass
(one ignored). **The 5 that fail all build Windows paths** (`C:\data\sub`, `D:\Backup\`) and
compare them as strings, which Linux's `Path` treats as one component: a test-fixture issue, not a
bug on Windows. The extraction is small: the shim plus that one function pair.

**Size and speed at 3.5 million items** (4 threads, warm):

| | Measured | PLAN §5.5 expected |
|---|---|---|
| Index in memory | **147 MB = 41.9 B/item** (27.8 B plus the name) | about 50 MB per million, 150–200 MB for 3–4 million: **matches** |
| Build from the tree | 0.5 s | 0.2 s over 3.7 million names (Sprawl, reported) |
| Saved as flat arrays | 137 MB = 39.1 B/item; written 0.35 s, read 0.07 s (warm) | about 50 B/item: **matches** |
| `readme`, `ext:rs`, `*.so size:>1mb`, `folder: test`, `dm:thisyear ext:toml` | 7–28 ms | first rows within 50 ms: **met** |
| `zzzqqq` (no hit, a full scan) | 21 ms | met |
| `regex:^lib.*\.a$` | **51 ms** | just over |
| `\include\ *.h` (a path query, 191,369 hits) | **93 ms** | **over** |
| Sort 191,369 hits by size | 7 ms | — |

So the 50 ms target holds for plain name queries on 4 cores; regex and path queries are over it
here. On the owner's PC with more cores they may meet it, and the planned protocol (a handle plus
rows fetched by window) could send the first rows before the scan ends; neither was tried. The
saved index is not Sprawl's: `CompactIndex` has no save or map today. The flat-array file here is
a first estimate built from its public accessors, not the real layout.

Neither corpus measured names with non-ASCII letters at scale. Sprawl stores them in a side list,
so a drive with many Turkish filenames may cost more per entry.

**Open for M4 (review of the pre-run-3 fixes, 2026-12-13, not fixed in the spike):** when the memory
ceiling refuses a packed-view replacement, the old packed view stays resident and further
replacement attempts are suppressed, so the change overlay can keep growing until replay itself
is refused. Under pressure the product index should drop the packed view and fall back to the
ordered map scan (`spikes/s5-service/src/index.rs:286`, `:385`; `memory.rs:35`). The ceiling is a
sampled admission check. Run 3 measured a 1.793 GiB high-water mark and did not exercise
the refusal path.

### After-reboot removal check

On 2026-12-14, after an ordinary reboot on the owner's PC, `s5-client.exe check-removal --after-reboot`
reported `SCM registration: absent` and `S5 directories and pending reboot entries: absent`.
All three Program Files installations and their six queued deletions are gone. S5 left nothing behind.
