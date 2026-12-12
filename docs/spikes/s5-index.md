# S5 index: the portable half (Linux)

**Status:** the portable half done. Run 2026-12-12 on Linux in a cloud machine. Nothing was
installed and nothing needed elevation. The service itself (demand start without UAC, MFT read,
USN replay, the pipe and its DACL, the unprivileged journal read) is **not run**: it needs the
owner's PC and his go-ahead. Code: `spikes/s5-index-portable/`
(`TZ=UTC cargo test --release --lib`; `TZ=UTC S5_COPIES=17 cargo run --release -- /`).

## What was run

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

## Not run (needs Windows, the owner's PC and his go-ahead)

- The throwaway demand-start service, its DACL, `StartService` unelevated with no UAC.
- The MFT read with every hard-link name; `FSCTL_ENUM_USN_DATA`; the USN cursor, replay after a
  day, and behaviour when the journal wrapped; `FSCTL_READ_UNPRIVILEGED_USN_JOURNAL`.
- The named pipe with its DACL; time from `StartService` to the first answer.
- Names with non-ASCII letters at scale (this tree had none; Sprawl keeps them in a side list,
  so a Turkish-named drive may cost more per item).
