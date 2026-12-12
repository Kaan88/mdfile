# M0 spike results

One page per spike: what was run, what it showed, and what was not run. PLAN.md §9 says what each
spike is for. Code is in `spikes/<sN-name>/` (throwaway; each folder builds on its own with
`cargo build --release`).

| Spike | Status (2026-12-12) | Page |
|---|---|---|
| S1 handler registry keys | Not started; needs a Windows 11 VM | — |
| S2 "show in folder" | Not started; needs a Windows 11 VM | — |
| S3 OLE drag and drop | Not run; reading notes on what the host lacks | [s3-ole-drag-drop.md](s3-ole-drag-drop.md) |
| S4 merged context menu | Not started; needs the owner's PC | — |
| S5 index service | Portable half done on Linux (query and index extracted from Sprawl, measured at 3.5 million items); the service part needs the owner's PC and go-ahead | [s5-index.md](s5-index.md) |
| S6 several windows | Done by reading the host: blockers listed, W1b sized at about 4–5 weeks; no window opened | [s6-several-windows.md](s6-several-windows.md) |
| S7 Recycle Bin and Quick access | Not started; needs the owner's PC and go-ahead | — |
| S8 lean baseline | Headless half done on Linux (the toolkit's listing at 1,000 and 100,000 entries); the window half needs Windows | [s8-lean-baseline.md](s8-lean-baseline.md) |

## Findings that bear on PLAN.md

None of these is a failed spike, so PLAN.md is unchanged; each is a candidate edit for the owner
to accept.

1. **§5.3 / F1b:** a 100,000-entry folder holds 36 MB of heap today (22 MB of entries plus 14 MB
   the `Listing` adds), and sorting it takes 110–400 ms. The compact entry should also absorb the
   `Listing`'s lower-case name copy and path index. (S8)
2. **§5.5 / M4:** the extraction out of Sprawl is small: `sprawl-core` as a crate is Windows-only,
   but its query, index and search modules need only a shim and a portable local-time function.
   (S5)
3. **§5.5:** at 3.5 million items on 4 cores, plain name queries take 7–28 ms, but regex and path
   queries take 51 and 93 ms, over the 50 ms first-rows target. Worth measuring on the owner's PC
   before designing around it. (S5)
4. **§6 row 15 / S3:** the host needs a switch to turn winit's drop target off and a way to draw
   from inside the drag loop; both are toolkit work. (S3 notes)
