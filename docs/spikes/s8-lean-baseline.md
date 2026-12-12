# S8 lean baseline: the headless half (Linux)

**Status:** half done. Run 2026-12-12 on Linux in a cloud machine, not on the owner's PC. The
window half (first frame, memory at 3 s, scroll frame times, five cold starts) is **not run** and
needs Windows. Code: `spikes/s8-lean-baseline/` (`cargo run --release`).

## What was run

The toolkit's `mdshared_app::dirlist` at the pinned commit `745a073` (it builds on Linux there),
on generated folders of 1,000 and 100,000 entries: names shaped like a Downloads folder (camera
names, spaces, numbered copies, 5% folders, 5% hidden, some Turkish and French letters). A
counting allocator measured the heap each structure holds. Machine: 4-core Xeon 2.1 GHz, ext4,
16 GB. Every read is warm (no root to drop the page cache). Two full runs; the 100,000 numbers
agreed within 15%.

| | 1,000 entries | 100,000 entries |
|---|---|---|
| `dirlist::read`, median of 5 (warm) | 1.2 ms | 148 ms |
| Heap held by the `Vec<Entry>` | 0.18 MB (185 B/entry) | **22.0 MB (220 B/entry)** |
| `Listing::set_entries` (lower-case names, index, sort by name, view) | 2.0 ms | **424–437 ms** |
| Heap the `Listing` adds on top | 0.16 MB | **14.0 MB (139 B/entry)** |
| `set_sort` Size / Modified / Kind / Name, descending | 0.2 / 1.4 / 1.8 / 1.7 ms | 112–127 / 144–172 / 340–401 / 371–373 ms |
| `set_filter("report")` | under 0.1 ms | 7–8 ms |
| Process resident memory after the listing | 2.8 MB | **43.7 MB** |
| What a compact entry would hold (PLAN §5.3: one folder path, names in an arena, integers) | 0.05 MB | 5.2 MB (52 B/entry) |

## What it shows

- **PLAN §5.3's "20+ MB per 100,000" is right for the entries alone (22 MB), but the `Listing`
  adds another 14 MB** (a second, lower-case copy of every name, the path index, the order and the
  view). Together that is 36 MB of heap and 44 MB resident: one 100,000-entry folder already uses
  the whole 30–50 MB budget before any window, font or icon. F1b's compact entry (about 5 MB) is
  needed for the budget, and the `Listing`'s lower-case copy and index should go into the same
  arena rather than sit beside it.
- **Sorting 100,000 entries takes 110–400 ms** (name and kind sorts are slowest: `natural_cmp`
  on every comparison). F1b's "sort off the UI thread above about 20,000 entries" is confirmed;
  at 1,000 entries everything is under 2 ms and can stay where it is. Precomputing a sort key
  per entry (rather than comparing names naturally on every comparison) is worth trying in F1b.
- Reading 100,000 entries is about 150 ms warm on Linux. NTFS on Windows reads differently
  (`FindFirstFileExW`), so this says little about the Windows number.

## Not run (needs Windows)

- First-frame time and cold starts with `app_skeleton` + `dirlist`, memory at 3 s, scroll
  frame times: they need the host on the owner's PC (or a VM, for numbers that are only
  indicative).
- Cold reads (page cache dropped) and the same folder on NTFS.
- mdview's own numbers to compare against.

The memory and sort findings above don't depend on the window and should hold on Windows, since
`Entry` and `Listing` are the same code there (only `hidden` is read differently).
