# Delete to the Recycle Bin (M3 task 5)

Headless: the engine, the helper process and the bin's own files. Nothing in the
window calls it yet. The rules are [PLAN §3.8](PLAN.md) and §5.4 ("The bin", "Bin
policy and recovery"), the review's gates 26 to 30, and
[S7](spikes/s7-bin-pins.md). **The Windows half has only been compiled so far (clippy
for `x86_64-pc-windows-msvc` on Linux). It first runs in CI.**

## Where things are

| File | What |
|---|---|
| `mdfile-core/src/ops/bin.rs` | The `Bin` trait, `BinTicket`, and what an implementation may claim |
| `mdfile-core/src/ops/recycle.rs` | Planning, running, recovery and undo |
| `mdfile-core/src/ops/fake.rs` | The fake's bin, and `BinTrouble`: eight ways Windows can misbehave; drives that are pulled or swapped |
| `mdfile-win/src/shell_host.rs`, `shell_host/` | The helper: protocol, both ends, and `IFileOperation` through hand-declared COM |
| `mdfile-win/src/ops/bin.rs` | `Bin` for `WinFs`: policy, tickets, search, restore, records |
| `mdfile-win/src/bin_record.rs` | Reads the bin's `$I…` records |

`Request::Recycle { items }` goes through the same `Engine::plan`, `execute`,
`reconcile`, `resume` and `undo` as every other operation. `Fs::bin()` gives the bin
where there is one.

## What a run does

1. **Plan.** Each item's real path (links and `subst` resolved), its identity and the
   size of everything in it. Refused, each with its reason: a drive without a bin, a bin
   that is off, more than the bin holds, more than it has room for, a link, a cloud file
   or a folder with one in it, a cloud service's own folder, a whole drive, something
   already in a bin, a volume without file identities, a name that is not valid Unicode
   (that item only), and anything that could not be read.
2. **Before each batch** of up to 16 items of one volume: the bin's room, and each item's
   identity, kind and size as they are now. A folder is measured again. This holds for a
   resume too, whatever its journal says. The first item for a volume goes alone, until
   one has reached the bin there.
3. **Intent.** One `RecycleIntent` line per item, flushed.
4. **Windows.** The helper performs one `IFileOperation` with
   `FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO | FOF_NO_UI | FOF_NO_CONNECTED_ELEMENTS |
   FOFX_EARLYFAILURE`. The fourth keeps Windows from taking `page_files` along with
   `page.htm`, or the reverse: nobody selected it, and no ticket would name it.
5. **Ticket.** One `Recycled` line per item, flushed after the batch: volume and file
   identity, original path, `$R…` name, and the deletion time from the bin's record.

An item counts as recycled only with a ticket, and as kept only when it is seen at its
place. Everything else is looked for: first at its place, then in the bin by its identity
and the path in the bin's record.

| After | The engine |
|---|---|
| Windows failed, or stopped before an item | Sees that it is there. An item the batch did not reach goes again |
| No answer; the helper is known to have ended | Looks for each item, records what it finds, sends nothing more in this run |
| No answer; the helper would not end | Records the items as unknown without concluding anything, sends nothing more |
| An item in neither place, or nobody could look | Reports it, records it as unknown, sends nothing more to that volume |
| The drive is not there, or another has its letter | Says that. No item on it is called gone; a later look finds it |
| A crash | `reconcile` looks the same way. `resume` carries the tickets over, found ones too, and sends what is still at its place, but nothing to a volume with an unknown item. `Decisions::trust_bin_again` is the owner's word that it may |

**If Windows deletes for good all the same.** `PreDeleteItem`'s flag is a guard, not a
guarantee. `PostDeleteItem` then reports success without a new item, and the helper's sink
answers with an error, which ends the operation. The next items are not reached. Should
Windows not heed that, a bin that never worked costs the one item that went ahead, and one
that stops working in the middle at most the rest of one batch, each reported by name.

There is no path from a failed recycle to a permanent delete: this code has no call that
deletes an item.

**Undo** goes through the tickets, the last one first. It renames the item back through a
handle that has been proven to be that item, and never replaces. A folder that is gone is
made again. An occupied name, an emptied bin and a folder that now leads elsewhere through
a link each keep the item where it is and say so. For the conflict sheet,
`Bin::restore(ticket, other name)` does "keep both". The `$I…` record is removed only
after the item is seen back at its place, only if it says what the ticket says, and only
while its `$R…` is gone. A file that was edited through another hard link comes back with
the edit, and the undo reports it.

## The helper

- `mdfile.exe --shell-host`, the first thing `main` looks at. It starts with the first
  batch and not before, so nothing of it touches the first frame.
- The parent starts its own program by full path, with Windows' system folder as the
  current one, and never looks it up.
- It takes requests only if standard input and output are both pipes made by the process
  that started it. Otherwise it exits with 2.
- Messages have a magic, a version and a length, with a limit on every count
  (`protocol.rs`). Anything malformed ends the conversation. A request names each item by
  path **and** identity.
- A job object ends it with the parent, however that ends, so no old helper still moves
  files while the next mdfile recovers.
- 20 s to start, 5 s to be gone after it was ended, and 60 s for a batch without any
  progress. While Windows' progress moves, the helper says so once a second and the 60 s
  start again, so a very large folder has the time it needs. It ends itself after
  5 idle minutes.
- `PreDeleteItem` refuses when Windows would not recycle, when the item is not the one
  asked for (so a folder is never taken apart), and when another file has the name by
  then. `PostDeleteItem` counts only with a new item. The parent then opens that item in
  this account's bin and compares its identity before it is a ticket.

## Policy and room

Off: `NukeOnDelete` for the volume, or the `NoRecycleFiles` policy. Capacity:
`MaxCapacity`, or 5 % of the drive where Windows has not set it yet, and at most what the
`RecycleBinSize` policy allows. Held: the sizes in the bin's records that still have
their item. The bin is listed again before every batch, and only records that are new since
the last look are opened, so a long job does not get slower with what it has put there.

**Cloud files.** A file that a cloud service marks and that is on this PC is an ordinary
item and counts with its size. A file that is not on this PC is refused, and so is a folder
the service looks after: listing it could make the service fetch what it should show. That
starts to matter once mdfile sees placeholders at all (HANDOFF, "Next work", 2). From then
on every OneDrive folder is refused, so whether a folder that is wholly on this PC can be
told apart safely has to be settled first.

## Differences from PLAN

| PLAN | Here | Why |
|---|---|---|
| UTF-16 path in the journal | UTF-8, and names that are not valid Unicode are refused | What the whole journal does until gate 18. The helper's protocol carries UTF-16 |
| S7 restored with the shell's undelete verb | A rename through a proven handle | The verb takes an item by name, and may ask or replace when the place is taken |
| "Report observed directory access-time drift" | Not reported | The engine reads no access times. The rename changes none |
| One helper for menus, icons, pins and more | The bin only | The others are M5. The protocol has room for more kinds |
| Yazi's code as the starting point | Its flags and its two checks, credited in `shell_host/recycle.rs` | No code was taken over, so no notice is needed. It builds on the `windows` crate, which mdfile does not use |

## Tests

- **On the fake** (`ops/tests/recycle.rs`, 40): every call fails, and the power or the
  process goes at every call, also in the middle of a batch. After each: nothing lost or
  doubled, every ticket true, resume finishes, undo restores the starting tree. Also each
  `BinTrouble`, a bin that changes at any call, a drive pulled at any call, an undo or a
  resume cut anywhere, items that grew since the plan, hard links, a second item of the same
  name.
- **Portable**: the protocol cut at every byte and over every limit, the wait for an answer,
  the bin's records, the argument.
- **Windows, engine on a thread** (`ops/bin_tests.rs`): kinds of items with dates,
  attributes, streams and a junction; a long path; files in use; a saved page and its
  folder, each by itself; a drive that is not there; false claims; a lost
  answer; a new process; a failure at every call on the real disk; restore collisions;
  the FAT volume.
- **Windows, the real helper** (`crates/mdfile/tests/recycle.rs`): one helper for all
  batches; the helper ended after 0 to 400 ms, with the same checks; who it listens to;
  and, on the volume in `MDFILE_TEST_SECOND_VOLUME`, that volume mounted in a folder, a bin
  that is off, too small, full or
  never set up, also with the engine's checks left out so that only the helper's guard
  stands.

These tests touch only items they made. What is left in the bin comes out by the test's
own tickets. The bin is never emptied. The settings are changed only on the volume that
variable names, and put back.

## Not known yet

- Whether Windows sets the recycle flag honestly when the bin is off or too small. The
  tests above print what it did. If one ever shows an item in neither place, that
  configuration has to be blocked before release (PLAN §5.4).
- Whether Windows heeds the error from `PostDeleteItem`. Its documentation says so, and a
  bin that deletes for good cannot be made on purpose here.
- Whether Windows reports progress while it counts a large folder. If not, 60 s is still
  the limit there.
- What Windows does with an item on a volume mounted in a folder. The test reports it.
- What Windows does to older items when the bin is full. The test reports it.
- Access rights after a restore, the bin window's refresh after one, OneDrive folders,
  antivirus locks, a real reboot in the middle, and the time per batch on a full bin.

## Before it is wired to the window

- A way for the owner to say `trust_bin_again`, with what went missing in the question.
  Until then the items stay where they are.
- The permanent-delete question for refused items (task 7), with `NotRecyclable`'s
  reasons in it.
- Run it on a worker. `WinFs` is one job's, so each would start its own helper: the queue
  (task 6) should keep one and pass it on.
- Tell the process to see cloud placeholders (HANDOFF, "Next work", 2).

## Questions for the owner

1. **A full bin.** mdfile refuses an item the bin has no room for. Explorer makes room by
   deleting the oldest items for good, without asking. Keep refusing, or do as Explorer
   does?
2. **Links.** Deleting a link or junction to the bin is refused for now. Allow it once a
   test shows that Windows moves only the link?
3. **FAT and exFAT drives.** Explorer has a bin on fixed ones. mdfile refuses, because a
   ticket could not prove which file it means there. Is the permanent delete with its
   question enough?
