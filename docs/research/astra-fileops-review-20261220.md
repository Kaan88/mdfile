# mdfile — file operations safety and performance review

**Review of `b882c83`, 20 December 2026**

I recommend keeping `CopyFile2`, parallel copying, the lightweight journal and the separate shell helper. I would change several safety decisions before M3 handles anyone's important files.

**The three biggest risks are deleting the source of a cross-volume move, trusting the Recycle Bin guard too much, and deleting files during crash recovery on insufficient evidence.**

The performance results are promising. They do not yet establish the speed of the production design.

I conducted a read-only review. I did not build anything, change files, perform file operations, or access the Recycle Bin.

### Evidence labels

- **[S]** Verified in source code or project documentation.
- **[MS]** Verified in Microsoft documentation.
- **[M]** Measured by the person or project identified.
- **[I]** My inference, recommendation or cost estimate.

All proposed PLAN wording and cost estimates below are **[I]**.

---

# 1. Ranked safety recommendations

## 1. Make verification compulsory before deleting a source

**Priority — Critical**

**Change this sentence** — `docs/PLAN.md:621–622`

> Cross-volume move = copy, verify if asked, delete the source last.

**Problem**

A successful copy does not establish that the destination has reached persistent storage. A power failure immediately after source deletion could leave the user with neither usable copy.

A second problem is that the source can change while being copied.

**Evidence**

- **[MS]** Windows normally caches writes. `FlushFileBuffers` requests that buffered information be written to the device. Microsoft warns that frequent flushing can be expensive. [File caching](https://learn.microsoft.com/en-us/windows/win32/fileio/file-caching) · [FlushFileBuffers](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-flushfilebuffers)
- **[S]** Raymond Chen describes a successful Windows copy followed by a crash that leaves a file containing zeroes. He also explains why a full-sized destination can still be incomplete. [When would CopyFile succeed but produce a file filled with zeroes?](https://devblogs.microsoft.com/oldnewthing/20190517-00/?p=102500)
- **[S]** rustyfiles documents a source disappearing during copying. Its mitigation holds a read handle that prevents deletion and renaming, but allows writes. It applies only to files of at least 1 MiB and proceeds if the hold fails. `fastcopy.rs:587–612`
- **[MS]** Windows sharing modes can prevent other opens requesting write or delete access. [CreateFileW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)

**Proposed replacement**

> A cross-volume move keeps the original until the destination has been copied, flushed, verified against a stable source, and recorded in a flushed journal. If any check fails or the source has changed, keep the source and report the incomplete move.

**Implementation**

- **[I]** Hold the source against modification and deletion for destructive moves, regardless of size. If that is impossible, allow a clearly reported copy without source deletion.
- **[I]** Verify content with a strong hash or direct byte comparison. Include alternate data streams when present.
- **[I]** Flush the destination using a suitable writable handle. Check the result.
- **[I]** Revalidate the source immediately before removing the selected directory entry. Prefer deletion through a verified handle. Avoid a gap where an unrelated replacement file could be deleted by name.
- **[I]** Treat verification failure, lost connections, write errors and uncertain device identity as reasons to retain the source.
- **[I]** Delete source directories only when their intended contents have been successfully moved and the directories are still empty.

**Cost — High for moves.** Verification requires extra reading and flushing introduces latency. I would leave ordinary copies fast and optional verification available there.

**[I]** I would also change `PLAN.md:1042`. Verification should only be deferrable for ordinary copies. A destructive cross-volume move should not ship without it.

---

## 2. Remove the absolute guarantee about the Recycle Bin

**Priority — Critical**

**Change this sentence** — `docs/PLAN.md:634–637`

> Its progress sink refuses any item that Windows would delete permanently instead of recycling [...] so a delete to the bin never silently becomes permanent.

**Problem**

The proposed safeguard is sensible. The documented API contract does not establish the guarantee claimed in the plan.

**Evidence**

- **[MS]** Microsoft's definition of `TSF_DELETE_RECYCLE_IF_POSSIBLE` is simply “Recycle on file delete, if possible.” [TRANSFER_SOURCE_FLAGS](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/ne-shobjidl_core-_transfer_source_flags)
- **[MS]** Returning an error from `PreDeleteItem` cancels that operation and subsequent pending operations. Microsoft does not document the presence of that flag as a guarantee about the eventual outcome. [PreDeleteItem](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-ifileoperationprogresssink-predeleteitem)
- **[MS]** `PostDeleteItem` provides the new Recycle Bin item. A fully deleted item produces a null pointer. By then the deletion has happened. [PostDeleteItem](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-ifileoperationprogresssink-postdeleteitem)
- **[MS]** `FOF_NO_UI` includes automatic confirmation and suppression of error dialogs. `FOFX_EARLYFAILURE` stops processing on errors. [Operation flags](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-ifileoperation-setoperationflags) · [FOF_NO_UI](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-shfileopstructw)
- **[S]** Yazi implements the proposed pre-delete check and additionally requires a returned bin item. Its actual combination includes `FOF_ALLOWUNDO`, which mdfile's plan omits. `recycle_sink.rs:82–104`, `shell_item.rs:108–118`
- **[M]** The owner's S7 test successfully recycled 20 eligible fixtures. It did not exercise disabled recycling, quota overflow, concurrent writers or removable drives. `docs/spikes/s7-bin-pins.md:93–135,159–164`

**[I]** I found no evidence proving that the guard fails on the owner's Windows build. Equally, I found no Microsoft guarantee that it covers every permanent-deletion scenario.

**Proposed replacement**

> Require the recycle flag before deletion and a successful, identifiable Recycle Bin item afterward. Refuse uncertain cases before submission. Treat quota and policy checks as estimates. Never automatically retry a failed recycle as permanent deletion.

**Implementation**

- **[I]** Keep the Yazi guard.
- **[I]** Require a successful per-item result, a non-null new item and a recoverable ticket.
- **[I]** Check `GetAnyOperationsAborted` even when `PerformOperations` fails. Microsoft explicitly requires this. [GetAnyOperationsAborted](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-ifileoperation-getanyoperationsaborted) **[MS]**
- **[I]** Use a small batch or one item at a time until the callback behaviour is established.
- **[I]** Refuse uncertain, oversized or unsupported cases. Offer the owner's separately confirmed permanent-delete action.
- **[I]** A helper timeout means *outcome unknown*. Reconcile before retrying.
- **[I]** If testing discovers a silent permanent deletion despite the guard, block that configuration. A stronger guarantee would require an independent recoverable copy or holding area.

**Cost — Medium.** More testing, occasional refusal and additional shell overhead.

---

## 3. Make replacement independent of the Recycle Bin

**Priority — Critical**

**Change this sentence** — `docs/PLAN.md:619–621`

> Replace = copy to `name.~mdfile-part`, then the existing file goes to the bin (ticket in the journal), then the new one is renamed in [...]

**Problem**

**[I]** There is a period when the original path is empty. During that period Windows can crash, antivirus software can block the rename, another program can create the destination, or a share can disconnect.

The old version also depends on a Recycle Bin ticket that can disappear independently.

### Which Windows operation should mdfile use?

| Method | Assessment |
|---|---|
| Current bin-then-rename | **[I]** Recoverable in favourable circumstances. There is a visible gap and a dependency on bin availability. |
| `ReplaceFileW` with backup | **[MS]** Provides replacement and backup functionality. It can merge old metadata and streams. Some failures leave the old file under another name. Its write-through flag is unsupported. |
| POSIX-style replacing rename | **[MS]** Can replace a file while existing handles continue accessing the old object. It supplies no independent undo backup. |
| Private backup followed by a non-replacing rename | **[I]** Straightforward recovery model. Still has a brief name gap, but keeps both versions under mdfile's control. |

Microsoft references — [ReplaceFileW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-replacefilew) · [Rename flags and POSIX semantics](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information)

**My recommendation**

**[I]** For M3, use a journalled backup on the destination volume. Investigate `ReplaceFileW` with a backup for ordinary local files, provided its metadata behaviour matches the desired replacement semantics.

**Proposed replacement**

> Copy the replacement to a unique temporary file on the destination volume. Verify and flush it. Preserve the old version under a unique recoverable backup name. Install the new version without overwriting an intervening file. Keep the backup until the replacement is confirmed and its undo policy is satisfied.

Additional requirements:

- **[I]** Generate short random temporary names. Create exclusively. Never reuse another operation's temporary file.
- **[I]** Keep the backup private and preserve its access restrictions.
- **[I]** Record every transition before depending on it.
- **[I]** If another file takes the destination name, preserve all versions and ask.
- **[I]** Do not use POSIX replacement to force through an ordinary sharing violation.
- **[I]** If a continuous, always-present destination name is required, make that a separate acceptance requirement and test the chosen Windows primitive.

**[MS]** `ReplaceFileW` can inherit named streams, encryption, compression and security information from the old destination. It even documents cases where an encrypted replacement becomes unencrypted. That deserves an explicit test before adoption.

**Cost — Medium to high.** Backup retention consumes disk space. Renaming the old file on its own volume avoids a second full data copy in ordinary cases.

---

## 4. Never automatically delete a crash survivor on metadata alone

**Priority — Critical**

**Change this sentence** — `docs/PLAN.md:624–629`

> [...] checked against the journal (size so far, creation time, file ID) and removed only if it is still the file mdfile was writing [...]

**Problem**

**[I]** A plan written before creation cannot contain the identity of a destination that does not yet exist.

There is an unavoidable interval between Windows creating the destination and mdfile durably recording its identity.

Even a correctly recorded identity cannot establish that the user has left the file untouched.

**Evidence**

- **[MS]** File IDs can be reused. Their behaviour depends on the filesystem. [BY_HANDLE_FILE_INFORMATION](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/ns-fileapi-by_handle_file_information)
- **[MS]** The copy progress message exposes the destination handle when a stream starts. This provides an opportunity to capture identity. [COPYFILE2_MESSAGE](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-copyfile2_message)
- **[S]** Raymond Chen's example establishes why expected file length cannot prove completion. [Copy and crash example](https://devblogs.microsoft.com/oldnewthing/20190517-00/?p=102500)
- **[MS]** FAT last-write times have two-second resolution. [WIN32_FIND_DATAW](https://learn.microsoft.com/en-us/windows/win32/api/minwinbase/ns-minwinbase-win32_find_dataw)

**Proposed replacement**

> Record the destination's volume and file identity as soon as available. After interruption, preserve every real-name file whose ownership or unchanged contents cannot be established. Resume, recover or ask. Never delete a file solely because its completion record is missing.

**[I]** I would distinguish these cases:

| Recovery finds | Action |
|---|---|
| Destination absent | Offer to restart |
| Destination matches complete source content | Offer to accept as completed |
| Known temporary file belonging to this operation | Recover or clean up after validation |
| Real-name file with uncertain contents | Preserve and report |
| Different file identity | Leave untouched |
| Source missing or changed | Preserve destination, require a decision |

**[I]** Change the invariant at `PLAN.md:657–659` too. “No partial file under a real name once recovery has run” conflicts with preserving uncertain files.

A better invariant is **no uncertain file is silently destroyed, and no incomplete copy is reported as complete.**

**Cost — Low to medium.** Some interrupted operations leave a file requiring the user's attention.

---

## 5. Turn the journal into a record of recoverable transitions

**Priority — Very high**

**Change this sentence** — `docs/PLAN.md:612–613`

> [...] flush before the first change; append a checksummed line as each step completes.

**Problem**

**[I]** A completion record can establish that mdfile observed success. It cannot establish that the underlying file data survived a power failure.

A crash can also occur after a destructive operation succeeds and before its completion record is written.

**[S]** rustyfiles already provides a useful small append-only format. It checksums records, stops reading at a torn record, batches writes and prevents another writer from opening the same journal. `journal.rs:1–10,28–64`

**Proposed replacement**

> Record planned actions, acquired identities, completed copies, verification, backup locations and destructive-action intent separately. Flush before irreversible actions. Recover by reconciling the journal with the actual files. A journal write or flush failure stops further destructive work.

**[I]** A cross-volume move should follow this order:

```text
Plan saved and flushed
    ↓
Destination created and identified
    ↓
Copy completed
    ↓
Destination flushed and verified
    ↓
Permission to remove source recorded and flushed
    ↓
Verified source removed
    ↓
Removal recorded
```

**[I]** Batch ordinary copy-completion records. Test batches of 64–256 records or 100–250 ms. Flush immediately at destructive boundaries. Multiple verified files can share one journal flush before their sources are removed.

**[I]** Also require:

- Lossless Windows filenames in journal records.
- Versioned records and sequence numbers.
- Exclusive ownership of active journals across mdfile processes.
- Idempotent recovery. Running recovery twice must be safe.
- Retention of unfinished journals regardless of the normal 30-day history limit.
- Recovery after the first frame, on workers.

**[MS]** Hardware support for write-through varies. An acknowledged flush cannot establish an unconditional guarantee about every physical device. [CreateFileW caching behaviour](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)

**Cost — Medium implementation effort.** Ordinary-copy overhead can remain small. Destructive operations pay extra flush costs.

**[I]** SQLite remains unnecessary for this design.

---

## 6. Resolve file identity and directory ancestry before acting

**Priority — Very high**

**Change this sentence** — `docs/PLAN.md:609–610`

> Plan on a worker: walk the sources, build the steps, find conflicts, check free space, names and path lengths.

**Problem**

**[I]** Comparing path strings cannot reliably detect a file copied onto itself or a destination inside the source.

Examples include mapped drives, `SUBST`, junctions, hard links and UNC aliases.

**Evidence**

- **[MS]** Windows provides a 128-bit file ID and volume serial number to compare two open files on a computer. [FILE_ID_INFO](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_id_info)
- **[MS]** Multiple hard-link names reference the same underlying file. Changes through one name affect the others. [Hard links and junctions](https://learn.microsoft.com/en-us/windows/win32/fileio/hard-links-and-junctions)
- **[MS]** Windows supports per-directory case sensitivity. [Case sensitivity](https://learn.microsoft.com/en-us/windows/wsl/case-sensitivity)
- **[S]** Yazi explicitly checks for copying onto the same underlying file. `copier/windows.rs:14–17`

**Proposed replacement**

> Resolve existing source, destination and parent identities. Reject self-copy and recursive destinations, including aliases. Recheck identities when executing destructive actions. Preserve per-directory case sensitivity and never follow a changed or unexpected reparse point.

**[I]** Require these behaviours:

- Walk destination ancestors by identity, including the nearest existing parent of a new destination.
- Deduplicate overlapping selections, such as a folder and one of its children.
- Reject replacing a file with another hard-link name for itself.
- Handle case-only renames as renames. Use a unique intermediate name only when required, with both steps journalled.
- Recognise that network identities may be unstable or incomparable across aliases. Refuse destructive actions when ambiguity remains.
- Lock overlapping operation paths against concurrent mdfile jobs. “Start now” must never override this protection.
- Revalidate parents at execution time. Planning alone cannot prevent a directory being exchanged for a junction while a conflict dialog is open.

**[MS]** Extended-length paths still have individual component limits, commonly 255 characters. A fixed suffix can make an otherwise valid filename invalid. [Maximum path length](https://learn.microsoft.com/en-us/windows/win32/fileio/maximum-file-path-limitation)

**Cost — Medium.** Extra handle opens and identity queries, especially on SMB. Cache directory identities within each job and repeat checks at destructive boundaries.

---

## 7. Define exactly what a successful copy preserves

**Priority — Very high**

**Change these sentences** — `docs/PLAN.md:614–616,622–623`

> `COPY_FILE_FAIL_IF_EXISTS` (keeps alternate streams, attributes and times [...]).

> Reparse points are acted on as themselves, never followed.

**Problem**

**[MS]** `CopyFile2` preserves extended attributes, NTFS alternate data streams and file attributes. It does not copy the original security attributes by default. [CopyFile2](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-copyfile2)

**[MS]** Destination filesystems differ considerably. FAT32 and exFAT cannot represent NTFS named streams. [Filesystem comparison](https://learn.microsoft.com/en-us/windows/win32/fileio/filesystem-functionality-comparison)

**[I]** A successful primary data-stream copy can therefore be insufficient for a safe move.

### Recommended policy

| File type | M3 behaviour **[I]** |
|---|---|
| Ordinary file | Copy normally. Preserve supported timestamps and attributes. |
| Alternate data streams | Preserve and verify every stream. Stop a destructive move if the destination cannot represent them. |
| EFS-encrypted file | Never silently produce a plaintext replacement. Retain the source if encryption cannot be preserved. |
| Sparse file | Request sparse preservation when supported. Check expanded space requirements otherwise. |
| Compressed file | Preserve content. Verify and report any required change in storage attributes. |
| Hard-linked files | Never describe separate copied files as preserving the original link relationship. |
| Symbolic link | Copy the link itself when supported. Otherwise report it. |
| Junction or unknown reparse point | Do not traverse automatically. Skip unsupported types explicitly. |
| OneDrive placeholder | Do not hydrate during planning, checking or background recovery. Require an intentional content operation. |
| Directory | Preserve supported metadata after its children have been processed. Account for directory streams and attributes. |

**[MS]** Windows exposes `COPY_FILE_COPY_SYMLINK`, `COPY_FILE_OPEN_AND_COPY_REPARSE_POINT`, `COPY_FILE_DIRECTORY` and `COPY_FILE_ENABLE_SPARSE_COPY`. Microsoft warns that callers must understand the meaning of a copied reparse point. Sparse preservation is available beginning with Windows 11 22H2. [Copy flags](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-copyfile2_extended_parameters)

**[MS]** Placeholder state can be identified from file attributes and the reparse tag. [CfGetPlaceholderStateFromAttributeTag](https://learn.microsoft.com/en-us/windows/win32/api/cfapi/nf-cfapi-cfgetplaceholderstatefromattributetag)

**[MS]** Sharing and opportunistic locks operate per stream. A hold on the ordinary stream alone does not establish that every stream is stable. [File streams](https://learn.microsoft.com/en-us/windows/win32/fileio/file-streams)

**Proposed replacement**

> Check source features against destination capabilities. Preserve all required data streams, encryption and supported metadata. Never silently discard unsupported data during a move. Classify reparse points before deciding how to copy them.

**Cost — Medium to high.** Most complexity belongs to exceptional files. Keep the ordinary-file path simple.

---

## 8. Strengthen Undo, cancellation and Explorer cut/paste

**Priority — High**

### Undo

**Change** — `docs/PLAN.md:630–632`

> Before undoing, each item is checked for change since we wrote it (size, time, and file ID where available); weak evidence asks.

**[I]** A user can edit a file without changing its size. Applications can restore timestamps. A hard-link alias can change the contents of a recycled file.

**Proposed replacement**

> Undo never automatically removes a file whose current contents cannot be confidently matched to the recorded result. Preserve externally modified files. Restore backups and bin tickets without overwriting intervening files.

**[I]** Use a content fingerprint where available. For ordinary copies without a recorded fingerprint, compare against a confirmed unchanged source or ask. Prefer recoverable removal for uncertain Undo actions.

### Cancellation and pause

**[MS]** The callback actions have different behaviours. [COPYFILE2_MESSAGE_ACTION](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ne-winbase-copyfile2_message_action)

| Action | Documented result |
|---|---|
| `CANCEL` | Deletes partial fragments |
| `STOP` | Leaves partial fragments |
| `PAUSE` | Normally leaves a restart header and partial file. Can complete successfully if already finished. |
| `QUIET` | Suppresses later callbacks |

**[MS]** `PAUSE` is documented as incompatible with `COPY_FILE_RESTARTABLE`.

**[I]** Add explicit states for cancellation requested, completed, paused and interrupted. Reconcile every in-flight file. Test cancellation arriving during the last callback.

### Explorer cut/paste

**[S]** `PLAN.md:985–987` already acknowledges the risk of Explorer also deleting the source.

**[MS]** Windows distinguishes an optimized move, where the target removes the source, from an unoptimized move, where the source application must remove it. For an optimized move, the performed drop effect is `DROPEFFECT_NONE`. Delete-on-paste uses separate completion signalling. [Shell data-transfer scenarios](https://learn.microsoft.com/en-us/windows/win32/shell/datascenarios)

**[I]** Add a §5.4 requirement that completion is reported only after actual completion. Never signal that Explorer should delete an entire selection when mdfile moved only part of it.

**Cost — Medium.** Mostly state management and integration testing.

---

# 2. Ranked performance recommendations

## 9. Measure the actual production design before fixing the performance target

**Priority — Highest performance recommendation**

**Change** — `docs/PLAN.md:616–619`

> Several files at once, sized by the slowest disk involved [...]

**[M]** The owner's benchmark shows excellent results.

| Workload | Direct ×8 | Direct ×16 | Temp + journal ×16 | robocopy ×16 |
|---|---:|---:|---:|---:|
| 10,000 small files, C→C | 1.264 s | **1.014 s** | 2.170 s | 1.424 s |
| Same, one folder | 1.987 s | **1.106 s** | 3.973 s | 1.538 s |
| Small files, C→D | 0.843 s | **0.811 s** | 1.384 s | 1.817 s |
| Mixed, C→D | 0.789 s | **0.291 s** | 0.823 s | 0.543 s |
| Two 1 GB files, C→D | 1.024 s | **0.578 s** | 0.582 s | 1.079 s |

Source — owner's `spikes/copy-speed/results-20261220.txt:4–12,24–62`.

### The most important benchmark finding

**[S]** The direct `parallel16` test passes `None` for the journal. `ours-safe16` enables both temporary filenames **and** journalling. `spikes/copy-speed/src/main.rs:95–116,147–149`

**[I]** The measured difference cannot be attributed entirely to the temporary rename. The chosen production path, direct filenames with journalling, has not been measured.

**[S]** Further differences include:

- The callback performs one atomic increment. `main.rs:86–92`
- The safe variant writes a completion record even when copying or renaming fails. It ignores some journal errors. `main.rs:108–114`
- Journalled paths use `to_string_lossy()`. `main.rs:101–102`
- Only the warm-up checks content. Timed rounds check aggregate count and byte length. `main.rs:166–168`
- The source is read before testing, warming the cache. `main.rs:153`
- External programs include process launch in their measured time. The internal timer begins inside the child process. `main.rs:147–165`

**[I]** These are reasonable shortcuts for an exploratory spike. They must be corrected before making a production performance claim.

**Proposed addition**

> Benchmark direct and temporary names independently of journalling. The acceptance figure uses the complete production path, including planning, conflicts, identity recording, journal writes and progress reporting.

Run all four variants:

| | No journal | Production journal |
|---|---|---|
| Direct name | Existing baseline | **Missing production measurement** |
| Temporary name | Missing isolation test | Existing combined measurement |

**Cost — Low.** A small harness extension.

---

## 10. Keep 16 as an NVMe ceiling. Tune by workload.

**Priority — High**

**[M]** On the owner's cross-drive small-file test, moving from eight to sixteen workers improved the median from 843 ms to 811 ms. In one folder on C:, the improvement was much larger.

**[I]** The two-large-file test cannot establish the value of sixteen concurrent copies. Only two files exist.

**[M]** rustyfiles reports a particular USB stick delivering about 6 MB/s in parallel against 19 MB/s sequentially. It also reports a DRAM-less NVMe drive improving from 5.7 seconds at eight workers to 4.1 seconds at sixteen. `fastcopy.rs:1465–1470`

**Recommended starting values [I]**

| Storage | Many small files | Large files |
|---|---:|---:|
| NVMe | 8–16 | 2–4 |
| SATA SSD | 4–8 | 2 |
| HDD | 1 | 1 |
| USB stick | 1 | 1 |
| Known external SSD | 2–4 | 1–2 |
| SMB | 2, test 4–8 | 1–2 |
| Unknown | 1–2 | 1 |

**Proposed replacement**

> Select concurrency from both endpoints and the workload. Apply one shared budget per physical device across jobs. Begin conservatively on unknown media. Use up to sixteen workers for small-file NVMe workloads.

**[I]** Keep big-files-first and folder spreading on SSDs. Test directory-local ordering on HDDs. Avoid automatically applying the SSD scheduling strategy to spinning disks.

**[S]** §5.2 still says “one worker per busy device” at `PLAN.md:556`. Clarify that this means a device coordinator with a bounded number of copy workers.

**Cost — Low initially.** Adaptive tuning can follow measured evidence.

---

## 11. Avoid unnecessary metadata calls and expensive progress callbacks

**Priority — High**

**[M]** rustyfiles reports that additional source handles increased a 10,000-file NVMe copy from 1.03 seconds to 2.46 seconds. The author suspects interference with opportunistic locks. The slowdown was measured. Its exact cause was not established. `fastcopy.rs:608–612`

**[MS]** `FindFirstFileExW` offers larger directory-query buffers. Enumeration records already provide size, attributes, timestamps and reparse tags. [FindFirstFileExW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-findfirstfileexw) · [WIN32_FIND_DATAW](https://learn.microsoft.com/en-us/windows/win32/api/minwinbase/ns-minwinbase-win32_find_dataw)

**Proposed addition**

> Reuse directory enumeration metadata. Cache volume capabilities per job. Obtain additional file handles where correctness requires them. Aggregate progress on workers and publish bounded updates to the UI.

**[I]** Specifically:

- Enumerate once. Avoid a separate `exists`, `metadata` and drive-type query for each file.
- Reuse the toolkit's listing code where its metadata is sufficient.
- Create parent directories before their children. Allow unrelated directory branches to proceed independently.
- Apply final directory timestamps after children are complete.
- Keep progress counters local to each worker.
- Publish progress roughly 10–20 times per second.
- Avoid allocations, path formatting, journal writes and UI messages on every chunk callback.
- Measure identity queries obtained from the existing callback handle against separate opens.

**Cost — Low to medium.** This is a promising way to recover some of the overhead introduced by safety checks.

---

## 12. Let Windows use its storage optimizations

**Priority — Medium**

### Large files and unbuffered I/O

**[MS]** Microsoft recommends `COPY_FILE_NO_BUFFERING` for very large files and discourages pausing copies using it. [Copy flags](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-copyfile2_extended_parameters)

**[M]** rustyfiles reports a 1 GB unbuffered copy taking 755 ms against 285 ms buffered in one experiment. `fastcopy.rs:614–615`

**[I]** Keep buffered copying as the default. Test unbuffered copying at 1, 8, 32 and 100 GB, particularly when the working set exceeds RAM. Compare durability and foreground responsiveness as well as return time.

### ReFS and Dev Drive

**[MS]** Starting with Windows 11 24H2 and Windows Server 2025, eligible Windows copy operations can use native ReFS block cloning. It requires suitable files on the same ReFS volume. [ReFS block cloning](https://learn.microsoft.com/en-us/windows-server/storage/refs/block-cloning) · [Dev Drive](https://learn.microsoft.com/en-us/windows/dev-drive/)

**[I]** Expect eligible `CopyFile2` operations to benefit. Microsoft's wording does not establish that every invocation or flag combination will clone. Verify the actual behaviour before claiming it.

### SMB and storage offload

**[MS]** Microsoft explicitly lists `CopyFile2` among APIs supporting transparent Offloaded Data Transfer. SMB also supports server-side copy mechanisms. [Windows offloaded data transfers](https://learn.microsoft.com/en-us/windows-hardware/drivers/ifs/offloaded-data-transfers) · [SMB server-side copy](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-smb/c82ff91d-28d8-4274-a2ab-c2f5ade26b98)

**[MS]** Restartable copying is slower. Low-free-space mode disables ODX and SMB offload. [Extended copy parameters](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-copyfile2_extended_parameters_v2)

**[S]** rustyfiles also documents serious SMB performance problems with restartable copies. `fastcopy.rs:600–604`

**Proposed addition**

> Prefer native Windows copying and its automatic optimizations. Enable special copy flags only for measured workloads. On SMB, resume completed files from the journal and restart an interrupted file unless reliable partial-file resumption has been demonstrated.

**Cost — Low.** No custom block-copying engine is justified yet.

---

## 13. Benchmark delete separately

**Priority — Medium**

**[M]** S7 recorded shell recycling times of 59.4 ms for a tiny file, 71.5 ms for a hard-link name, and 856.6 ms for a 200 MiB file. The same large-file scenario had previously taken approximately 62 ms. `docs/spikes/s7-bin-pins.md:84–105`

**[I]** These single-item timings cannot predict deleting 10,000 files.

**Proposed addition**

> Measure permanent deletion and recycling separately. Reuse the helper process. Batch shell operations while retaining individual results and exact tickets. Resolve policy once per volume and refresh it before committing a batch.

**[I]** Test recycling a selected folder as one item against individually recycling its children. For permanent deletion, test bounded parallel file deletion followed by deepest-directory-first removal.

**[I]** Never recursively delete newly discovered children that were absent from the approved plan.

**Cost — Medium.** Shell batching requires careful handling when an item is refused partway through.

---

# 3. What the benchmark should measure next

**[I]** Retain the owner's existing measurements as the warm-cache baseline. Add the following matrix.

| Dimension | Required cases |
|---|---|
| Storage | Same NVMe, different NVMe, SATA SSD, HDD, USB stick, external SSD, SMB |
| Cache | Warm, after reboot, dataset larger than RAM |
| Antivirus | Defender enabled by default, existing disabled baseline for comparison |
| File distribution | One folder, 100 folders, deeply nested tree, 100,000 files |
| File sizes | Empty, 4 KB, 64 KB, mixed, 1 GB, 8 GB, 32 GB+ |
| Concurrency | 1, 2, 4, 8, 16, optionally 32 |
| Engine | Direct, temporary, both with and without journal, full production engine |
| Operation | Copy, replace, same-volume move, cross-volume move, Undo, permanent delete, recycle |
| Destination | Empty, 10% conflicts, 100% conflicts, nearly full |
| SMB | Local-to-share, share-to-local, same-server share-to-share, disconnected share |

### Record three different completion times

1. **[I] Visible completion** — when the copy operation reports success.
2. **[I] Flush completion** — when the necessary file and journal flushes have succeeded.
3. **[I] Verified completion** — when content and required metadata have been checked.

**[I]** Use actual interruption tests to establish survival after a crash. A flush timer alone is insufficient evidence.

**[I]** For every timed round, validate every relative filename and file's contents outside the measured interval. Include empty directories, streams and metadata where applicable. Do not rely on aggregate byte counts.

**[I]** Report medians, individual results, variability, throughput, CPU, peak memory, disk and network traffic, UI responsiveness and cancellation latency.

**[MS]** Microsoft provides a Defender performance analyzer that identifies expensive files, extensions and processes. [Microsoft Defender performance analyzer](https://learn.microsoft.com/en-us/defender-endpoint/tune-performance-defender-antivirus)

**[I]** Keep the existing `robocopy /MT:16` target for ordinary copies. Use equivalent completion guarantees when comparing verified moves or durable copies.

**[I]** An unsafe copy winning a benchmark must never compensate for a failed safety test.

---

# 4. Concrete M3 acceptance tests

**[I]** These are proposed release gates. Run them exclusively against generated fixtures, disposable volumes, isolated test profiles and controlled network shares.

| # | Test | Required result |
|---|---|---|
| 1 | Fail every filesystem call in sequence | Originals remain recoverable. Journal matches the outcome. |
| 2 | Kill the process immediately after destination creation | No unrelated file is removed during recovery. |
| 3 | Kill halfway through a preallocated large file | Full apparent size is never accepted as proof of completion. |
| 4 | Kill after successful copying but before journal completion | Completed data survives recovery. |
| 5 | Kill between every replacement transition | Old and new versions remain recoverable. |
| 6 | Interrupt a disposable VM during a move | After restart, at least one complete version survives. |
| 7 | Fill the journal volume independently of the destination | Further destructive actions stop. |
| 8 | Tear or truncate each journal record | Recovery accepts only valid records and remains safe when repeated. |
| 9 | Modify the source during copying | Changed source is never deleted. |
| 10 | Delete, rename or exchange the source during copying | No replacement file is deleted accidentally. |
| 11 | Create the destination after conflict planning | New occupant survives. Conflict is reported again. |
| 12 | Edit a copied file, retaining size and timestamp | Undo preserves the edit. |
| 13 | Edit through another hard-link name | Undo and restoration detect or preserve changed contents. |
| 14 | Copy onto self through hard link, mapped drive, `SUBST` or UNC | Operation is rejected safely. |
| 15 | Copy a directory inside itself through an alias | No recursion or partial tree creation. |
| 16 | Exchange a destination parent for a junction during conflict handling | Nothing is written outside the approved tree. |
| 17 | Rename `Photo.jpg` to `photo.jpg` | Correct result in ordinary and case-sensitive folders. |
| 18 | Test long paths, maximum-length names and unusual UTF-16 names | No truncation, collision or lossy journal recovery. |
| 19 | Copy streams, EFS, sparse, compressed and directory metadata | Supported data survives. Unsupported destructive moves stop. |
| 20 | Enumerate placeholders and junction loops | No unintended download or traversal. |
| 21 | Remove USB media during copying and reconnect a different device at the same letter | No destructive resumption against the wrong device. |
| 22 | Disconnect SMB before and after the server receives an operation | Reconcile uncertain outcomes before retrying. |
| 23 | Lock source, destination, backup and temporary files independently | Clear failure. No forced overwrite or lost original. |
| 24 | Cancel at start, during a stream and on the last callback | Accurate individual outcomes. Safe cleanup. |
| 25 | Add a child to a source folder during a move | Newly added child survives. |
| 26 | Recycle with disabled policy, missing settings, insufficient quota and oversized files | No silent permanent deletion. |
| 27 | Change bin occupancy between planning and execution | Safety survives the stale estimate. |
| 28 | Kill the shell helper before and after `PostDeleteItem` | No blind retry. Exact recovery or explicit uncertainty. |
| 29 | Restore identical basenames in reverse order after restart | Correct files return to their respective locations. |
| 30 | Restore after the original path has been occupied | Existing occupant survives. |
| 31 | Execute overlapping jobs from two mdfile processes | No double execution, double recovery or unintended overwrite. |
| 32 | Explorer cut/paste in both directions with skipped, failed and cancelled items | No double deletion. No skipped source disappears. |
| 33 | Run recovery twice, then Undo twice | No additional unintended filesystem changes. |
| 34 | Deny antivirus-like access temporarily during publication | Bounded retries. Old version remains recoverable. |

**[I]** For each test, independently compare the surviving tree with a saved fixture manifest. Include content, alternate streams, names, identities where meaningful and unrelated sentinel files.

**[I]** Process termination tests and sudden power-loss tests should be separate. Killing mdfile leaves Windows' cache alive.

---

# 5. Decisions I would keep

| Decision | Assessment |
|---|---|
| Native `CopyFile2` | **[MS/I]** Good compatibility, progress support and automatic storage optimizations. |
| Parallel file-level copying | **[M]** Strong improvement on the owner's NVMe hardware. |
| `COPY_FILE_FAIL_IF_EXISTS` | **[MS]** Correct default against destination races during ordinary creation. |
| Non-replacing same-volume rename | **[MS/I]** Efficient and avoids accidental replacement. [FILE_RENAME_INFO](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_rename_info) |
| Lightweight append-only journal | **[I]** Appropriate for the executable-size budget if destructive transitions are properly recorded. |
| Shell helper for recycling | **[I]** Preferable to maintaining a private implementation of Windows' bin format. |
| Exact bin tickets | **[M]** Supported by the owner's successful S7 restoration fixtures. |
| Skipping conflicts by default | **[S/I]** Sensible and consistent with `PLAN.md:362–370`. |
| Fake filesystem with exhaustive failure injection | **[S/I]** One of the strongest parts of §5.4. |
| No UI-thread filesystem calls | **[S/I]** Essential for unreliable media and offline shares. |
| Avoiding rustyfiles as a dependency | **[I]** Its experience is valuable. mdfile benefits from owning a smaller engine with its own invariants. |

---

# 6. Where I disagree with today's decisions

**[I]** Five decisions deserve revision.

1. **Optional verification for destructive moves.** Make it compulsory before removing the original.
2. **The claimed Recycle Bin guarantee.** Keep the guard and reduce the claim to what the API and tests establish.
3. **Recycling the old version before publishing its replacement.** Prefer a recoverable same-volume backup.
4. **Automatic deletion of real-name crash survivors.** Preserve uncertain files, even if that leaves an untidy directory.
5. **Attributing the entire measured slowdown to temporary filenames.** The benchmark also enabled journalling.

**[I]** I would retain direct-to-real-name copying for ordinary new files, subject to the revised recovery rule. It remains a reasonable compromise for this product.

---

# 7. Decisions only the owner can make

| Question | My recommendation **[I]** |
|---|---|
| May a cross-volume move take longer than a copy? | Yes. Require verification before source deletion. |
| Should an interrupted ordinary copy occasionally leave a file requiring attention? | Yes. Prefer that outcome to deleting an uncertain file. |
| May replacement Undo consume additional disk space? | Yes. Use recoverable backups with a visible storage limit and retention policy. |
| What happens when Windows cannot reliably recycle an item? | Refuse recycling. Offer a separate permanent-delete confirmation. |
| Should ordinary copies expose their destination name before completion? | Yes by default for speed. Consider an optional protected-copy mode for watched folders and important exports. |
| Should unsupported file features be discarded automatically? | No. Explain what would be lost and retain the original. |

---

# 8. Sources reviewed

### Project and measurements [S/M]

- `docs/PLAN.md:77–88,121–127,348–385,547–564,604–661,828–829,985–987,1014,1037–1046`
- `docs/BRIEF.md:29–36,61–69`
- `docs/spikes/copy-speed.md:3–41`
- `spikes/copy-speed/src/main.rs:1–178`
- `spikes/copy-speed/results-20261220.txt:1–63`
- `spikes/copy-speed/README.md:1–10`
- `docs/spikes/s7-bin-pins.md:68–164,226–238`

### External source code [S]

Yazi, confirmed checkout `cc02615`.

- `yazi-fs/src/trash/windows/recycle_sink.rs:82–104`
- `yazi-fs/src/trash/windows/shell_item.rs:104–118`
- `yazi-fs/src/trash/windows/trash.rs:239–240`
- `yazi-fs/src/copier/windows.rs:10–87`
- `yazi-fs/src/mover/mover.rs:41–94`

rustyfiles, confirmed checkout `2916fe12`.

- `crates/rf-win/src/fastcopy.rs:587–631,1464–1503`
- `crates/rf-win/src/fileops.rs:664–672,812–829`
- `crates/rf-win/src/engine_guard.rs:1–28`
- `crates/rf-win/src/journal.rs:1–64`

### Microsoft and other primary references

- [CopyFile2](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-copyfile2), [copy parameters](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-copyfile2_extended_parameters), [V2 parameters](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-copyfile2_extended_parameters_v2), [callback actions](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ne-winbase-copyfile2_message_action)
- [ReplaceFileW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-replacefilew), [MoveFileExW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw), [SetFileInformationByHandle](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-setfileinformationbyhandle)
- [CreateFileW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew), [FlushFileBuffers](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-flushfilebuffers), [file caching](https://learn.microsoft.com/en-us/windows/win32/fileio/file-caching)
- [Shell operation flags](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-ifileoperation-setoperationflags), [PreDeleteItem](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-ifileoperationprogresssink-predeleteitem), [PostDeleteItem](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-ifileoperationprogresssink-postdeleteitem), [transfer flags](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/ne-shobjidl_core-_transfer_source_flags)
- [File identity](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_id_info), [hard links](https://learn.microsoft.com/en-us/windows/win32/fileio/hard-links-and-junctions), [streams](https://learn.microsoft.com/en-us/windows/win32/fileio/file-streams), [EFS](https://learn.microsoft.com/en-us/windows/win32/fileio/file-encryption), [filesystem capabilities](https://learn.microsoft.com/en-us/windows/win32/fileio/filesystem-functionality-comparison)
- [ReFS cloning](https://learn.microsoft.com/en-us/windows-server/storage/refs/block-cloning), [Dev Drive](https://learn.microsoft.com/en-us/windows/dev-drive/), [ODX](https://learn.microsoft.com/en-us/windows-hardware/drivers/ifs/offloaded-data-transfers), [robocopy](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/robocopy)
- [Shell clipboard formats](https://learn.microsoft.com/en-us/windows/win32/shell/clipboard), [Shell data-transfer scenarios](https://learn.microsoft.com/en-us/windows/win32/shell/datascenarios)
- Raymond Chen's [copy-success and power-loss explanation](https://devblogs.microsoft.com/oldnewthing/20190517-00/?p=102500)

---

**Final assessment [I]**

The architecture is worth keeping. The most valuable improvement is a simple rule applied consistently across copying, moving, replacing, recycling and Undo.

**Whenever mdfile is uncertain which version contains the user's work, preserve every version and explain what happened.**

That rule matters more than winning another few hundred milliseconds in a copy benchmark.