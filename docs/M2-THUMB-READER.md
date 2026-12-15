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

**Production stays blocked on both scan identity and placeholder safety.**

- A matching size and two timestamps do not prove the scanned object was
  the object found at the **first** lookup. `CompactEntry` lacks the scan
  volume/file ID and change time. The ID comparison covers the interval
  from directory lookup to handle open only. A same-stamp swap before lookup or a
  change after return requires stronger scan identity and caller-side
  invalidation. A returned byte vector is not a perpetual identity token.
- `FILE_ATTRIBUTE_RECALL_ON_OPEN` is an enumeration-only indication. A
  later `FileBasicInfo` query cannot be relied on to repeat it. Reject both
  that bit and `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` wherever reported.
  Windows placeholder compatibility mode can mask placeholder attributes
  and reparse information from an application. The reader neither changes
  nor verifies process/thread compatibility mode. A clean directory record
  and clean handle metadata therefore do not prove local residency.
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

Nine targeted tests passed: literal path policy, simulated unsafe attributes
and drive redirections, a multi-chunk file with cancellation at every check,
stamp/size and writer denial, replacement between lookup and open, simulated
mid-read and post-read identity changes, and background restoration after
unwind. A separate control holds all stamps and the volume equal and changes
only the opened file ID. Both real reparse tests ran without skips: one file
symlink and one directory symlink, each pointing inside its own disposable
fixture. On hosts lacking symlink privilege or support, check `--show-output`
for `SKIP` (Windows errors 1314 or 50); the harness counts early returns as passes.
No live providers, network mappings, registry changes or shell launches.

With fresh temporary `LOCALAPPDATA` and `APPDATA`, disposable test `TEMP`
and `TMP`, and `MDFILE_NO_STATE`, `MDFILE_SKIP_NET_TESTS` and
`MDFILE_SKIP_DISCOVERY` all set to `1`:

```text
cargo test --offline --locked -p mdfile-win --lib thumbnail -- --show-output
cargo clippy --offline --locked -p mdfile-win --tests -- -D warnings
```
