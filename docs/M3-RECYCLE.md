# Delete to the Recycle Bin (M3 task 5)

Headless: the engine, the helper process and the bin's own files. Nothing in the
window calls it yet. The rules are [PLAN §3.8](PLAN.md) and §5.4 ("The bin", "Bin
policy and recovery"), the review's gates 26 to 30, and
[S7](spikes/s7-bin-pins.md). **It has run on Windows Server 2025 in CI, but not all of it:
[what is still to be shown](#not-known-yet).** No run has been green yet. The last one never
started, because the repository's Actions budget was spent (2026-12-23).

## Where things are

| File | What |
|---|---|
| `mdfile-core/src/ops/bin.rs` | The `Bin` trait, `BinTicket`, and what an implementation may claim |
| `mdfile-core/src/ops/recycle.rs` | Planning, running, recovery and undo |
| `mdfile-core/src/ops/fake.rs` | The fake's bin, and `BinTrouble`: ten ways Windows can misbehave; drives that are pulled or swapped |
| `mdfile-win/src/shell_host.rs`, `shell_host/` | The helper: protocol, both ends, and `IFileOperation` through hand-declared COM |
| `mdfile-win/src/ops/bin.rs` | `Bin` for `WinFs`: policy, tickets, search, restore, records |
| `mdfile-win/src/bin_record.rs` | Reads the bin's `$I…` records |

`Request::Recycle { items }` goes through the same `Engine::plan`, `execute`,
`reconcile`, `resume` and `undo` as every other operation. `Fs::bin()` gives the bin
where there is one.

## What a run does

1. **Plan.** Each item's real path (links and `subst` resolved), its identity and the
   size of everything in it. Refused, each with its reason: a drive without a bin, a bin
   that is off, more than the bin holds, more than it has room for (less a margin of 1/64 of
   its capacity, 64 MB at most), an item that is gone or cannot be read, a link, a cloud file
   or a folder with one in it, a cloud service's own folder, a whole drive, something
   already in a bin, a volume without file identities, a name that is not valid Unicode
   (that item only), and anything that could not be read.
2. **Before each batch** of up to 16 items of one volume: the bin's room, and each item's
   identity, kind and size as they are now. A folder is measured again, by its listings: each
   file with its content or with the space it takes on the disk, whichever is more. This holds for a
   resume too, whatever its journal says. The first item for a volume goes alone, until
   one has reached the bin there.
3. **Intent.** One `RecycleIntent` line per item with a file's date as it is now, flushed. An
   edit between the plan and the delete is therefore no "change made after it was deleted".
4. **Windows.** The helper performs one `IFileOperation` with
   `FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO | FOF_NO_UI | FOF_NO_CONNECTED_ELEMENTS |
   FOFX_EARLYFAILURE`. The fourth keeps Windows from taking `page_files` along with
   `page.htm`, or the reverse. Without it Windows does that and reports only the page.
   Right before each item the helper looks at it once more, see below.
5. **Ticket.** One `Recycled` line per item, flushed after the batch: volume and file
   identity, original path, `$R…` name, and the deletion time from the bin's record.

An item counts as recycled only with a ticket, and as kept only when it is seen at its
place. Everything else is looked for: first at its place, then in the bin by its identity
and the path in the bin's record.

| After | The engine |
|---|---|
| Windows failed | Sees that the item is there. One the batch did not reach goes again |
| The helper stopped an item before Windows was let at it, or its turn never came, and it is not at its place | Somebody renamed, moved or saved it anew. Says so, and holds nothing against the bin |
| A refused folder was asked for again and no answer came | What was said about the others stands. The folder is looked for if the helper has ended, and is unknown otherwise. Nothing more is sent. If the question never got out, the refusal stands |
| No answer; the helper is known to have ended | Looks for each item, records what it finds, sends nothing more in this run |
| No answer; the helper would not end | Records the items as unknown without concluding anything, sends nothing more |
| An item in neither place, or nobody could look | Reports it, records it as unknown, sends nothing more to that volume |
| The drive is not there, or another has its letter | Says that. No item on it is called gone; a later look finds it |
| A cancel | The item Windows is at is finished. The rest of the batch stays and is not called failed |
| A crash | `reconcile` looks the same way. `resume` carries the tickets over, found ones too, and sends what is still at its place, but nothing to a volume with an unknown item. `Decisions::trust_bin_again` is the owner's word that it may |

An item that was never handed over is not "missing" when its drive is away: nothing is held
against that drive's bin. An undo does not vouch for an item that a helper which would not end
still has, even if it is at its place. Two things are for whoever calls the engine:

- `Outcome::untrusted_bins` names the drives where an item went missing. Pass them on in the
  next job's `Decisions::untrusted_bins`, or that job sends the next one after it.
- `Reconciliation::sent_before()` names the items that were handed over without an answer and
  are at their place. A resume sends them again. The owner may have put one back by hand, and
  nothing on the disk tells that apart, so the question has to name them.

`Decisions::trust_bin_again` counts for a new job as for a resumed one.

**If Windows deletes for good all the same.** It does. An item larger than its bin comes to
`PreDeleteItem` with the flag that promises to recycle it, is deleted for good, and is reported
as a success (0x00270008) without a new item. The flag was honest only for a bin that is off.
So the helper asks no flag about size: in `PreDeleteItem` it reads the item and the bin again
with the engine's own rules (`recycle::Room`), and it holds a file open against writers until
Windows is done with it, a cloud service's file on this PC too. A file somebody has open for writing stays. A folder cannot be held;
the margin is what stands between it and that. This last look opens every entry of a folder,
because a listing does not say what is in named streams. How Windows counts a folder is not
known, so mdfile takes the larger number throughout. Should something still go that way, the helper's
sink answers `PostDeleteItem` with an error, which ends the operation. The next items are not reached. Should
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
  start again. Our own measuring counts as progress. Windows gives few signs of its own (two in
  1.6 s for 4,000 files), so a folder with some hundred thousand files may well go 60 s without
  one. The helper is then ended, the folder is looked for, and the rest of the job stays. It ends itself after
  5 idle minutes.
- While it works it takes one more message, `Stop`: no further item is begun, not even one that
  has just been measured.
- `PreDeleteItem` refuses when Windows would not recycle, when the item is not the one
  asked for (so a folder is never taken apart), when another file has the name by then, and
  when it does not fit or cannot be checked. For a path over 260 characters the shell may use
  short names; the disk is asked what they stand for. `PostDeleteItem` counts only with a new item. The parent then opens that item in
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
starts to matter once mdfile sees placeholders at all (HANDOFF.md, "Next work", 2). From then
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

- **On the fake** (`ops/tests/recycle.rs`, 52): every call fails, and the power or the
  process goes at every call, also in the middle of a batch. After each: nothing lost or
  doubled, every ticket true, resume finishes, undo restores the starting tree. Also each
  `BinTrouble`, a bin that changes at any call, a drive pulled at any call, an undo or a
  resume cut anywhere, items that grew since the plan, hard links, a second item of the same
  name.
- **Portable**: the protocol cut at every byte and over every limit, the wait for an answer,
  asking again for a refused folder, the bin's records, the argument.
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
own tickets or by the item's identity. The bin is never emptied. Settings, and a drive letter,
are changed only on a volume labelled `MDTEST` with an empty bin
(`mdfile-win/src/ops/spare_volume.rs`); on any other the test fails before it touches anything.

## What Windows did

Windows Server 2025, 2026-12-23, runs 51407408633, 51412762625 and 51415241214.

| Case | What happened |
|---|---|
| Bin off | The flag is not set. The item is refused and stays |
| 3 MB into a bin of 2 MB, helper without its own check | Flag set, deleted for good, reported as done |
| The same with the check | Refused, stays |
| A bin whose settings were never written | Works |
| `page.htm` without `FOF_NO_CONNECTED_ELEMENTS` | `page_files` goes too, and only the page is reported |
| A path of 330 characters | Refused at first by our own comparison of names; goes and comes back since the disk is asked |
| A volume mounted in a folder, without a letter | Goes to that volume's own bin; Windows names the place by the folder's long name |
| A folder with a read-only file in it | "Access denied" (0x80270021), left whole; taken two seconds later |
| A folder with a read-only or hidden folder, streams, a junction | Goes |
| 4,000 files in 40 folders | 1.6 s; two signs of progress from Windows, 41 from our own measuring |
| Helper ended after 0 to 217 ms in a batch of 16 | Two cuts fell between items (5 and 10 of 17 in the bin). Nothing lost, resumed and undone |
| A cancel during the first batch | Took effect before the second one |

## Not known yet

Written as tests that print what they see, and not run, because the Actions budget was spent:

- Whether Windows heeds the error from `PostDeleteItem`: small, oversized and small in one
  batch without the helper's check (`windows_deletes_what_is_larger_than_the_bin_and_stops_when_told`).
- At which size it starts to delete for good, for a file
  (`nothing_that_mdfile_lets_through_is_over_windows_limit`) and for a folder, where it may count
  the disk space or the streams (`no_folder_that_mdfile_lets_through_is_over_windows_limit`).
- That `Stop` works inside a batch. The runs so far only cancelled between two
  (`a_cancel_stops_the_helper_between_two_items`, `a_cancel_while_an_item_is_measured_keeps_it`).
- How long Windows is silent over a large folder (`a_large_folder_goes_and_is_heard_of_meanwhile`,
  now 20,000 files, prints when each sign came).
- What code Windows reports for an item the helper stopped. If it is a success, an item that was
  also renamed counts as missing, unless another file had its name.
- What it does to older items when the bin is full (`what_windows_does_when_the_bin_is_full`).
- How soon a folder with a read-only file is taken when it is asked again
  (`a_folder_with_a_read_only_file_is_taken_when_windows_is_asked_again`), and with it whether
  the three tries in `shell_host/again.rs` are enough.
- An undo to a volume mounted in a folder.

Beyond CI: access rights after a restore, the bin window's refresh after one, OneDrive folders,
antivirus locks, a real reboot in the middle, and the time per batch on a full bin.

## Before it is wired to the window

- A way for the owner to say `trust_bin_again`, with what went missing in the question.
  Until then the items stay where they are.
- The permanent-delete question for refused items (task 7), with `NotRecyclable`'s
  reasons in it.
- Run it on a worker. `WinFs` is one job's, so each would start its own helper: the queue
  (task 6) should keep one and pass it on.
- Tell the process to see cloud placeholders (HANDOFF.md, "Next work", 2).

## Questions for the owner

1. **A full bin.** mdfile refuses an item the bin has no room for. Explorer makes room by
   deleting the oldest items for good, without asking. Keep refusing, or do as Explorer
   does?
2. **Links.** Deleting a link or junction to the bin is refused for now. Allow it once a
   test shows that Windows moves only the link?
3. **FAT and exFAT drives.** Explorer has a bin on fixed ones. mdfile refuses, because a
   ticket could not prove which file it means there. Is the permanent delete with its
   question enough?
