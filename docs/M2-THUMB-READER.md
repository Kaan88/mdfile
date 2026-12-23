# M2 Grid: Windows thumbnail reader

Used by the live Grid through [the controller](M2-THUMB-CACHE.md).
`mdfile_win::thumbnail` exports, for a dedicated worker thread only:

- `background(job)` enters Windows thread background mode before invoking
  the job, restores priority on return or unwind, and reports priority
  failures. Wrap the entire read/decode/resize job.
- `read_listed(file, max_bytes, cancelled)` returns the encoded bytes and the
  `FileIdentity` they came from: volume, 128-bit file ID and change time.
  `Listed` carries the native path, size and both dates of the row, and
  `scanned`, a time no later than the start of the scan that listed it.
- `recheck(file, was, cancelled)` succeeds if the name still leads to that
  exact, unchanged file. It asks the parent folder and never opens the file.

Check the pool token and drive retirement in `cancelled`. Cancellation is
cooperative; a synchronous OS call can still stall. Never wait for this work
on the GUI thread. Non-Windows builds refuse all three.

## Is it the listed file?

`CompactEntry` has no file ID or change time, and the toolkit is not changed
for this. Size and two dates can be copied onto another file. The reader
therefore uses the **change time**, which NTFS moves on every write, rename,
attribute change and date change, also when a program puts the old dates back.
A file whose change time is not at least 32 ms (two clock ticks) before
`scanned` is refused. So a file swapped in by a rename after the listing, or
rewritten with its old dates, fails even though the row still matches.

This was chosen over looking up the file ID when a row first becomes visible.
That lookup would come after the scan too, so it could adopt a swapped file as
the listed one. It also needs no handle kept on the folder between scans.

A refused file shows its icon until the next scan. The watch starts one about
100 ms after a change it sees, and local panes rescan every 30 s regardless.

**Guaranteed** when `read_listed` returns bytes, on a volume that maintains
change times (NTFS): the file had the listed name, size and dates, had not
been changed or renamed since before the scan, and kept its ID, attributes,
size and times through the read. `recheck` proves the same file is still there
with the same change time.

**Not guaranteed:**

- Renaming a *parent folder* does not touch the change time of the files in
  it. A whole folder swapped for another after the scan, holding an older file
  with the same name, size and dates, is read as the listed file.
- A program can set the change time itself. Setting the system clock back
  between the scan and the swap has the same effect.
- A write through a mapped view or a handle that stays open can reach the
  folder record late. Reads compare the handle as well; `recheck` cannot. A
  picture read during such a write can be a mix of old and new. The watch
  report at the end of the write drops it.
- A file edited through another **hard link** to it, in another folder, may
  update neither this folder's record nor its watch until someone opens the
  file under this name. The old picture can stay until then.
- The bytes say nothing about later changes. The caller must recheck on each
  scan and drop pictures on watch reports.

## Cloud files

Windows can present a OneDrive placeholder to a program as an ordinary local
file. For each call the reader sets this thread to `PHCM_EXPOSE_PLACEHOLDERS`
with `RtlSetThreadPlaceholderCompatibilityMode`, reads the mode back before
anything is opened, reads it back again before returning a result, and
restores the previous mode. If setting or either check fails, the call fails
and the icon stays. The listing itself is not exposed, so a masked file can
look eligible in the Grid and is then refused here.

Exposed, everything OneDrive manages carries a reparse tag, **downloaded files
and the folders themselves included**, and every reparse point is refused. So
a OneDrive folder, including a Pictures folder that OneDrive backs up, shows
icons only. Allowing downloaded files would need its own decision.

## What the reader verifies

Only absolute drive paths (also `\\?\X:\…`) with literal components qualify.
No UNC, relative traversal, alternate streams, wildcards or lossy conversion.
The current DOS device mapping must name a direct `\Device\HarddiskVolumeN`.
The worker opens that native volume root, not the mutable drive alias, and
checks the mapping again before and after reading. Every handle must report
a local disk and the same nonzero volume serial.

Each child is queried by name through its retained parent with
`NtQueryDirectoryFile(FileIdExtdDirectoryInformation)`. The file's own name
must match exactly, as the listing gave it. A folder may be asked for in
another case or by its short name, as the address bar allows; it is then
opened by the name on disk. Check the returned
attributes, tag and ID before opening. Open one component relative to
the parent with `OBJ_DONT_REPARSE`, `FILE_OPEN_REPARSE_POINT` and
`FILE_OPEN_NO_RECALL`; verify the opened ID against the directory record.
Windows rejected `FILE_DIRECTORY_FILE` combined with no-recall on the test
machine, so both basic and standard handle information must confirm directory
type before descent. No fallback path open. Unsupported information classes,
missing permissions and unverifiable identity
can legitimately leave an icon. The walk retains at most 256 directories.

Reject reparse, offline, recall, pinned/unpinned, virtual and device
attributes. Every handle shares reading, writing and deleting: a save, rename
or delete goes ahead while a picture is read, and the read then fails one of
the comparisons below. Ancestors stay open so that each step is relative to a
checked folder.
Check the scan size, creation and last-write times against both the entry
and opened file, compare the entry change time, and require that it predates
the scan. Reserve the exact
nonzero length within the caller's bound. Before each 64 KiB chunk and
after the final read, compare volume, 128-bit ID, flags, size, creation,
write and change times on that same handle. Recheck ancestors before and
after reading. No decoding, cache, shell dispatch or persistent state.

## Remaining limits

- A file whose change time lies in the future (a drive last written on a PC with
  a fast clock) shows its icon until the clock has passed it.
- A program that reserves the full size and fills the file while keeping it open
  can give a partly grey JPEG. The watch report at close drops it.
- Only local drive letters on filesystems with extended directory
  information. FAT and exFAT cards and sticks are expected to show icons.
- Any open file gets in the way of three things, whatever it shares: a program
  that asks for the file **exclusively**, an old-style replace that insists on
  a closed target, and renaming a folder *above* the open file. They can fail
  for as long as one read (at most 4 MB in the Grid, at low priority) or one
  recheck (folders only) takes. Yielding to an exclusive open would need an
  oplock.
- Name lookup and opening are distinct operations. A replacement can reach
  a no-recall, no-follow open before its ID/attributes are rejected. No user
  mode check atomically binds attribute validation to each read. Sharing
  restrictions do not freeze metadata or all mapped writes. The reader
  cannot prove that arbitrary filesystem filters honor no-recall, or that a
  provider never hydrates on open. It relies on the exposed attributes of the
  directory record, checked before any open of that name.
- `max_bytes` bounds encoded payload only. The caller owns decoder limits,
  concurrent memory reservations, stale-result handling and the Grid cap.

## Verification

**Portable (run on Linux):** the placeholder mode with a simulated thread that
masks a dehydrated file, a mode that is rejected, not in effect or lost during
the read, restoration after unwind, and the change-time bound.

**Windows CI, 2026-12-23 (run 51366250939 on `d8db579`), passed:** a same-size, same-date swap refused by read and recheck and
accepted only after a later scan; a rewrite with restored dates; a file changed
as the scan starts; and the real thread mode, starting from
`PHCM_DISGUISE_PLACEHOLDER`, at every cancellation check.

**CI run 51382439662 (2026-12-23) also passed** a rename, a delete
followed by a new file, a save in place and a replace by rename, each tried at
every point where a read or a recheck pauses; a folder typed in another case.

**Only a PC with OneDrive can check** that an online-only file and an
online-only folder stay online-only after scrolling a Grid over them, with
Files On-Demand on, and what Windows reports for downloaded files.

**Windows, 2026-12-15.** Nine targeted tests of the earlier reader passed:
literal path policy, simulated unsafe attributes
and drive redirections, a multi-chunk file with cancellation at every check,
stamp/size, replacement between lookup and open, simulated
mid-read and post-read identity changes, and background restoration after
unwind. A separate control holds all stamps and the volume equal and changes
only the opened file ID. Both real reparse tests ran without skips: one file
symlink and one directory symlink, each pointing inside its own disposable
fixture. On hosts lacking symlink privilege or support, check `--show-output`
for `skipping` (Windows errors 1314 or 50); the harness counts early returns as passes.
No live providers, network mappings, registry changes or shell launches.

With fresh temporary `LOCALAPPDATA` and `APPDATA`, disposable test `TEMP`
and `TMP`, and `MDFILE_NO_STATE`, `MDFILE_SKIP_NET_TESTS` and
`MDFILE_SKIP_DISCOVERY` all set to `1`:

```text
cargo test --offline --locked -p mdfile-win --lib thumbnail -- --show-output
cargo clippy --offline --locked -p mdfile-win --tests -- -D warnings
```
