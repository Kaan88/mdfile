# S7 — Recycle Bin and Quick access

Windows 11 26H2, build **26300.10248**, on the owner's PC on 2026-12-13. The
stored desktop DPI was 96 (100%). The run used the current Windows token
without UAC. The harness is in [spikes/s7-bin-pins](../../spikes/s7-bin-pins/README.md).
The original release build succeeded and all four original Rust tests passed.

## Review accounting — first D: pass

The prior transcript retained all four case rows. The original scratch logs
are no longer present. The transcript captured the exact names for Sprawl.
The shell callback logged only that a new item was returned. Its raw pair
names and the link between that callback item and the recovered payload
cannot be independently established from the record.

| Case | $I / $R names | Original path recorded by $I | Restore path | Hash matched |
|---|---|---|---|---|
| Sprawl #2 | $ISO9ZDX.txt / $RSO9ZDX.txt | D:\s7-spike\s7-test-sprawl-2\s7-test-same.txt | Normal case exit, exact-pair fallback move | Yes, fixture #2 |
| Sprawl #1 | $IH25VTP.txt / $RH25VTP.txt | D:\s7-spike\s7-test-sprawl-1\s7-test-same.txt | Normal case exit, exact-pair fallback move | Yes, fixture #1 |
| IFileOperation #2 | Unknown | D:\s7-spike\s7-test-shell-2\s7-test-same.txt | Normal case exit, exact-pair fallback move | Yes, fixture #2 |
| IFileOperation #1 | Unknown | D:\s7-spike\s7-test-shell-1\s7-test-same.txt | Normal case exit, exact-pair fallback move | Yes, fixture #1 |

All four rows recorded OriginalExact=true, Shell=null,
Restore.Method=exact payload recovery, OrphanRemoved=true, SourceAtEnd=true
and Changed=[]. In the original harness, these were normal End-S7Case rows.
The fallback moved the $R to the original path, then removed the orphan $I.
End-S7Case compared the restored SHA-256 with the digest captured from the
created fixture before deletion. The row logged the comparison, without the
digest bytes. The creation strings independently yield SHA-256
81009185a315334c6a1e3aced0f15133f0a5ac97ef2bf6d7eedf6323c9ae3211
for #1 and 0af8d1b0429ef849163b3dbffe3a67ed4023a7a92b9f9455230c0330e02c1303
for #2. The outer cleanup branch did not perform these four moves.

The read-only review found the same five raw D: names and historical
name-set fingerprint. Two $I records had paired $R payloads and one extra
$R had no $I. Neither current $I named a fixture. The path hashes below
are SHA-256 of the stored path encoded as UTF-8.

| Current D: $I original path | SHA-256 | Deletion time category |
|---|---|---|
| not spike | 97f217243c5e2927536fd6a50a2934f0a3ce4f018076253a844627f8b3d58225 | Before the earlier S7 run |
| not spike | ed6a000829d64ba4bd83811981a4ec80dc3d97cb12b76f9685fd535e1705cb98 | Before the earlier S7 run |

The trace supports recovery of four spike payloads, and there is no evidence
of an owner item being taken out. It does not conclusively establish that only
spike-owned bin items were touched. The shell pair provenance was not logged
and the name-set comparison cannot establish continuous payload identity.

## Harness after review

The revised harness logs the receipt returned by the direct writer or the
PostDeleteItem callback before validating it or binding the shell item.
It compares the recorded $I bytes and checks the payload manifest and file
ID before restore. The bin identity probe opens only the receipt's matching
$R in the current user's bin on the original volume, with reparse points
rejected. Orphan cleanup checks the
restored payload, reopens the exact $I exclusively, verifies its bytes and
the absence of $R, and removes the opened record by handle. The direct
writer skips a name with an existing $R even when its $I is absent. A
collision at the rename rolls back the newly created $I.

New endpoint snapshots hash the $I metadata and include redacted per-item
rows. They hash payload bytes only for receipt-backed fixtures. The pin
endpoints use the same per-item shell classifier, with DestList as a count
cross-check. Pin and unpin each have a 15-second child-process timeout.
Uncertain results are observed separately and stop the run for review.

The hardened harness has never run end to end. Verification has been
limited to the release build, Rust unit tests, and offline PowerShell checks.
The preceding review's live profile check was the read-only D: accounting
above.

Three limits remain:

- Endpoint snapshots do not fingerprint owner $R payload contents. A
  same-size payload swap could pass the comparison.
- Pin attribution assumes exclusive use of the profile.
- A concurrent writer can create the $R after the name check. A crash before
  the rename or rollback can leave that $R next to the new $I as a
  mismatched pair.

## Deletion and restore

The table records the completed matrix. Each number is one elapsed time in
milliseconds, inside a fresh helper process. Sprawl's measurement includes
the live quota and existing-record scan. The IFileOperation measurement
includes COM initialization, shell item creation and the operation through
its completion callback. Timings varied during the run on this active PC.
For example, the first C: pass took about 62 ms for the shell's 200 MiB case.
The completed pass took 857 ms. These are observations of the two paths on
this machine.

| Fixture | Sprawl writer | IFileOperation | Result after shell restore |
|---|---:|---:|---|
| Small, 16 bytes | 259.6 | 59.4 | Matched |
| Large, 200 MiB of written data | 215.2 | 856.6 | Matched |
| Read-only attribute | 190.7 | 230.7 | Matched, including read-only |
| Long path, 323 / 321 UTF-16 code units | 184.0 | 383.4 | Matched |
| Unicode, including a supplementary character | 204.9 | 275.5 | Matched |
| Tree with a subdirectory and two files, 23 bytes total | 178.6 | 223.9 | Both directories' last-access times changed |
| One name of a two-link file | 171.7 | 71.5 | Matched, including file ID and link count |
| Open by another handle sharing delete | 146.4 | 88.1 | Matched |
| Open by another handle denying delete sharing | 136.5, Win32 32 | 66.0, callback 0x80270027 | Both left the source intact and made no $I/$R pair |
| D: same basename in two directories, #1 | 2.9 | 49.8 | Matched after restoring #2 first |
| D: same basename in two directories, #2 | 3.7 | 43.7 | Matched |

All 20 eligible deletions were visible in the shell's Recycle Bin namespace.
The exact $R item was bound by its full physical bin path using case-insensitive
Windows path comparison. The shell fields gave the expected original parent,
deletion time to whole seconds and exact byte size, including the tree size.
Every $I record was version 2 with a UTF-16 path and terminator, a matching
byte count and a FILETIME within the operation window. The shell used the
extended-path prefix for its long-path $I path and original-location field.
Sprawl used a plain absolute path. Both forms restored to the intended location.

The baseline was silent IFileOperation recycling with
FOFX_RECYCLEONDELETE | FOF_NO_UI, without FOF_ALLOWUNDO or
FOFX_ADDUNDORECORD. The shell's
successful deletion callback returned 0x00270008 and a new item.
For the locked fixture it returned 0x80270027 and no new item, with
GetAnyOperationsAborted true. The FinishOperations callback delivered zero.
The PerformOperations wrapper printed zero for any successful HRESULT, so
the exact success value is unknown. Sprawl failed opening the source
before it wrote a record. No writer-only functional failure was observed in
the completed matrix.

Every eligible item in the completed matrix restored via the shell's undelete
verb. The two D: pairs stayed in the bin together until both delete helpers
had exited. The harness rebound each ticket and restored #2, then #1, to
their distinct parents and checked their distinct content hashes. The
post-restore checks included path, SHA-256, creation time, last-write time,
last-access time and attributes. Only the two directory last-access times
in each tree differed. Every shell restore left its test $I orphan in this
run. The harness checked the record's original path and the absence of its
$R before removing that exact test record.

An early pass used a file-only timestamp setter on directories and failed to
prepare the tree. It also compared bin path spelling case-sensitively and
missed the four D: rows in the shell view. The fallback and its evidence
limits are documented above.
The completed pass used directory timestamp setters and case-insensitive path
matching and exercised shell undelete for all 20 items. No payload required
permanent deletion from the bin.

## Volume policy

The independent registry read used the volume GUID at the drive's mount point
and the per-volume Explorer BitBucket key. The writer reported the same
capacity less its counted $I sizes on each NTFS volume. No setting was changed.

| Volume | Filesystem | MaxCapacity (MiB) | NukeOnDelete | Held bytes | Writer room (bytes) |
|---|---|---:|---:|---:|---:|
| C: | NTFS | 49,621 | 0 | 1,180,495,836 | 50,850,893,860 |
| D: | NTFS | 99,722 | 0 | 166,257,113 | 104,399,838,759 |
| E: | NTFS | 49,740 | 0 | 0 | 52,156,170,240 |
| F: | exFAT | 14,257 | 0 | — | No user bin folder |
| G: | FAT32 | 49,617 | 0 | — | No user bin folder |

F: and G: were fixed drives. A read-only probe of each reached the writer's
bin-folder check, which returned Win32 2 before any write. Live deletion on
these volumes was outside the two authorized fixture roots. No removable
volume was mounted. Live NukeOnDelete=1, missing quota settings, quota
overflow, concurrent writers, interrupted writes, and restore collisions were
not exercised. No OS or Explorer restart was performed.

## Quick access

The test folder appeared exactly once in each namespace after pintohome.
The matching AutomaticDestinations file's DestList stream was version 6.
It reported ten pins, with the exact fixture path at pin index 9. After
unpinfromhome, both shell views had zero matches and DestList reported
nine pins and no record for the fixture. The matching CustomDestinations
file existed and was 24 bytes when read after unpin. It contained no test
path. The automatic store's bytes changed across pin and unpin, as shown
by its SHA-256 moving from 9d52fe20f875… while pinned to 0a4f9b687a2c…
after unpin. [DestList field layout for the parser](https://github.com/libyal/dtformats/blob/main/documentation/Jump%20lists%20format.asciidoc#21-destlist-stream)

Shell automation returned mixed rows from both the Quick access
{679F85CB-0220-4080-B29B-5540CC05AAB6} and Home
{F874310E-B6B7-47DC-BC84-B9E6B38F5903} namespaces. The shell's folder-only
filter returned 12 folders at baseline. The first nine produced exactly the
same ordered hash as the nine folders identified by the English Unpin from
Quick access verb. The other three were outside the pin list. Enumerating
folder rows and classifying them by the unpin command is a candidate for
mdfile's helper. The localized label was exercised here. Canonical verb
discovery across locales and Windows builds remains open.

The Google Drive context menu handler timed out during verb discovery and
held shell callers after both actions took effect. A separate read-only
shell query confirmed the pin and unpin. The stalled spike callers were
retired after their results were checked.

## Before/after diff

The historical comparison returned **zero differing rows** for its sampled
fields. The shell bin row hashes sorted shell item paths. Each drive row
hashes sorted $R/$I names, including pre-existing orphan names. These
fingerprints cover name sets. They leave payload identity, sizes, deletion
FILETIMEs and $I original paths unverified.

For both pin rows, the baseline selected actual pins using the English unpin
verb. The final capture used the DestList pin count (nine) and took the first
nine folder rows from each namespace. It establishes agreement of those
ordered paths with the baseline and agreement of the observed pin count.
It does not independently classify every final row as pinned or establish
full pin-record equality. The test fixture's absence from the entire folder
enumeration and from DestList was checked separately.

| Inventory | Before | After | SHA-256 on both captures |
|---|---:|---:|---|
| Recycle Bin shell | 438 | 438 | 5f46f35d2f3eb8283ef832dd2333cde1bb83f3c6846290b7d2b9a1bbbe168828 |
| C: raw $R/$I names | 1,199 | 1,199 | 7cc290f1afeac66640f14a76ac05c6c06556f36919e3d018cb144bbcb55f828b |
| D: raw $R/$I names | 5 | 5 | 821dcd3fc86b715b0e2e1876ae07db294a35af2d19589f1b9a9a7f8dec70698b |
| E: raw $R/$I names | 0 | 0 | 4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945 |
| F: no user bin folder | 0 | 0 | 4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945 |
| G: no user bin folder | 0 | 0 | 4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945 |
| Quick access pins | 9 | 9 | ac5dddfd254467f27346270c830d821cf033ac103e8cb7e7628277a726666a34 |
| Home pins | 9 | 9 | ac5dddfd254467f27346270c830d821cf033ac103e8cb7e7628277a726666a34 |

Both %TEMP%\s7-spike and D:\s7-spike were verified absent. The two mapped
network volumes were outside the local raw-bin inventory.

## Proposed PLAN.md changes

- **§3.8 and §5.4 / M3.** Keep a Sprawl-style writer as the candidate for
  no-silent-permanent-delete behavior. Preserve the exact volume and pair
  names, original UTF-16 path and source identity in the journal. Restore
  through that ticket with destination-conflict handling, and reconcile its
  owned orphan $I after verifying the payload moved. Preserve creation and
  last-write times and report directory access-time drift where observed.
- **§5.4 / M3.** Resolve per-volume policy and estimate occupancy off the UI
  thread. Budget the batch and refresh the quota check before committing
  changes. Add disposable-volume tests for disabled or missing settings,
  full bins, concurrent changes and interruption after the $I flush but
  before the $R rename. Recover from a durable journal in a fresh process
  and test writes through a surviving hard-link alias while the deleted
  name is in the bin. These remain open. A no-bin result follows the
  explicit permanent-delete confirmation in the brief.
- **§7 and §8 / M5.** Enumerate Quick access or Home folder rows in the shell
  helper. Distinguish pinned folders from frequent ones and validate a
  locale-independent classifier across supported builds. Invoke
  pintohome/unpinfromhome on bound items and re-read the shell view.
  Keep the existing local-pin fallback and keep Jump List parsing out of
  the product. Supervise both verb discovery and invocation with a timeout.
  The live run observed a stall during invocation as well as discovery.
