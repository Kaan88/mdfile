# M2 Grid: Windows thumbnail reader

**Worker API only; not enabled in production.** `mdfile_win::thumbnail`
exports two functions:

- `background(job)` enters Windows thread background mode before invoking
  the job, restores priority on return or unwind, and reports priority
  failures. Wrap the entire read/decode/resize job on a dedicated worker.
- `read_local(path, size, modified, created, max_bytes, cancelled)` returns
  the encoded bytes or an I/O error. Supply the native path and both original
  scan timestamps. Check the pool token and drive retirement in `cancelled`.
  Cancellation is cooperative; a synchronous OS call can still stall.
  Never wait for this work on the GUI thread. Both APIs reject non-Windows.

## What the reader verifies

Only absolute drive paths (also `\\?\X:\…`) with literal components qualify.
No UNC, relative traversal, alternate streams, wildcards or lossy conversion.
The current DOS device mapping must name a direct `\Device\HarddiskVolumeN`.
The worker opens that native volume root, not the mutable drive alias, and
checks the mapping again before and after reading. Every handle must report
a local disk and the same nonzero volume serial.

Each child is queried by exact UTF-16 name through its retained parent with
`NtQueryDirectoryFile(FileIdExtdDirectoryInformation)`. Check the returned
name, attributes, tag and ID before opening. Open one component relative to
the parent with `OBJ_DONT_REPARSE`, `FILE_OPEN_REPARSE_POINT` and
`FILE_OPEN_NO_RECALL`; verify the opened ID against the directory record.
Windows rejected `FILE_DIRECTORY_FILE` combined with no-recall on the test
machine, so both basic and standard handle information must confirm directory
type before descent. No fallback path open. Unsupported information classes,
missing permissions, inexact case/short aliases and unverifiable identity
can legitimately leave an icon. The walk retains at most 256 directories.

Reject reparse, offline, recall, pinned/unpinned, virtual and device
attributes. Keep all ancestors open without delete sharing; allow directory
writes so ordinary child renames can proceed. The leaf shares only reads.
Check the scan size, creation and last-write times against both the entry
and opened file, and compare the entry change time. Reserve the exact
nonzero length within the caller's bound. Before each 64 KiB chunk and
after the final read, compare volume, 128-bit ID, flags, size, creation,
write and change times on that same handle. Recheck ancestors before and
after reading. No decoding, cache, shell dispatch or persistent state.

## Remaining limits

- A matching size and two timestamps do not prove the scanned object was
  the object found at the **first** lookup. `CompactEntry` lacks the scan
  volume/file ID and change time. A same-stamp swap before lookup or a
  change after return requires stronger scan identity and caller-side
  invalidation. A returned byte vector is not a perpetual identity token.
- Name lookup and opening are distinct operations. A replacement can reach
  a no-recall, no-follow open before its ID/attributes are rejected. No user
  mode check atomically binds attribute validation to each read. Sharing
  restrictions do not freeze metadata or all mapped writes. The reader
  cannot prove that arbitrary filesystem filters honor no-recall, or that a
  provider never hydrates on open. The absolute no-placeholder-open and
  no-recall guarantees remain unverified. Keep the production gate closed.
- `max_bytes` bounds encoded payload only. The caller owns decoder limits,
  concurrent memory reservations, stale-result handling and the Grid cap.

## Verification (Windows, 2026-12-15)

Six targeted tests passed: literal path policy, simulated unsafe attributes
and drive redirections, a multi-chunk file with cancellation at every check,
stamp/size and writer denial, replacement between lookup and open, simulated
mid-read and post-read identity changes, and background restoration after
unwind. The two real file tests used newly created disposable local fixtures.
No live providers, network mappings, registry changes or shell launches.

With fresh temporary `LOCALAPPDATA` and `APPDATA`, disposable test `TEMP`
and `TMP`, and `MDFILE_NO_STATE`, `MDFILE_SKIP_NET_TESTS` and
`MDFILE_SKIP_DISCOVERY` all set to `1`:

```text
cargo test --offline --locked -p mdfile-win --lib thumbnail
cargo clippy --offline --locked -p mdfile-win --tests -- -D warnings
```
