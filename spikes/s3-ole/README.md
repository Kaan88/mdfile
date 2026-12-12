# Spike S3: OLE drag and drop inside the toolkit's loop

Throwaway code for milestone M0 (docs/PLAN.md §9, row S3). The page that explains it and holds
the result table is [docs/spikes/s3-ole.md](../../docs/spikes/s3-ole.md). **Prepared, not run**:
nothing here has been built or run on Windows yet.

A copy of `app_skeleton` (the toolkit at `745a073`, pinned in `Cargo.toml`) with six rows. The
rows are real files, made in `%TEMP%\s3-ole` each time the program starts. It does three things:

- **Drop target.** winit's own drop target is taken off the window and ours is put on
  (`OleInitialize`, `RegisterDragDrop`). While files are dragged over the window the row under
  the pointer is lit, with the effect it would have (Copy, Move, Link) written on it. A drop is
  logged with the file names.
- **Drag source.** Press on a row and move: the row and the one after it (two files) are
  dragged out with `DoDragDrop`, as a `CF_HDROP` data object. Explorer, the desktop and other
  programs can take them. Our own rows take them too.
- **Is the window alive?** `ticks` is advanced by a worker ten times a second through the
  host's `Proxy`; `frames` counts draws. During a drag both should keep moving. When the drag
  ends, one log line says how many frames were drawn and how many ticks arrived during it.

## Build and run

On the Windows PC, from this folder (Rust stable, 2024 edition; the toolkit comes by git, so
the PC needs access to `github.com/Kaan88/markdown-shared-rs`):

```
cargo run                 the drag out runs from the message pump (expected to keep the window alive)
cargo run -- --inline     the drag out runs inside the host's event handler (the baseline)
```

Cargo's defaults only: no custom target or build folder. `cargo test` also runs here (and on
Linux) and tests the platform-free logic: 32 tests.

**The Windows modules (`ole.rs`, `defer.rs`) have not been through a compiler.** The signatures
were read from the `windows` 0.62.2 source, and `app.rs`, `hooks.rs` and `proposed.rs` were
checked against the real toolkit on Linux with those two stubbed out. Expect to fix a few small
errors on the first build, and paste them back.

Everything the run says is also printed to the console (stderr), with times, so run it from a
terminal and keep the text.

## What to do

Make a folder on the desktop with two or three files for dragging in. Keep Explorer's window
beside the spike's.

1. **In from Explorer.** Select two files, drag them over the rows slowly. Watch: the row under
   the pointer lights and says `Copy`; moving to another row moves the light; leaving the window
   puts it out; `ticks` and `frames` keep moving the whole time. Hold Ctrl, Shift, then Alt
   while over a row: the word changes (Copy, Move, Link). Drop on a row: a `DROP of 2 ... on row N`
   line names both files. Drop on the empty space below the rows: `on the list`.
   The spike only logs a drop: it tells the source that nothing was done, whatever the word
   said, so a Move drop never makes the source delete its files.
2. **In, the odd cases.** Drag a single file; a folder; text selected in an editor or a browser
   (no light and a "no drop" cursor expected); a file with an accented or emoji name. Drag in and
   press Esc before dropping: the light goes out, no drop line.
3. **Out to Explorer.** Press on a row and move the pointer a little: the drag starts. Drop on an
   Explorer folder on another drive and on the same drive. Explorer moves on the same drive by
   default, which takes the files out of `%TEMP%\s3-ole`; hold Ctrl to copy (the files are made
   again the next time the program starts). Check both files arrive, with the right names.
4. **Out to the desktop.** The same.
5. **Out onto our own rows.** Press on a row and drag over the other rows (the drop target runs
   inside our own drag). Do the rows light while the drag is running, or only after it? (This is
   the case that needs the window to repaint during `DoDragDrop`.)
6. **The baseline.** Repeat 3 and 5 with `cargo run -- --inline`. Compare the final line of each
   drag: `frames drawn during it` and `ticks that arrived during it`. Expect them near zero
   inline. Watch Task Manager's CPU for the process during a long inline drag (winit re-posts
   a paint request for each one it cannot serve).
7. **After a drag.** Does the pointer still hover the right row, is any row stuck pressed, does
   a click on a row select it, do the caption buttons work?
8. **Scale and screens.** Set the display scale to 150% or 200% and repeat 1: is the lit row the
   one under the pointer? Move the window to a second monitor (and one to the left of the
   primary) and repeat.
9. **A program that is not Explorer.** Drag a row out onto a text editor and a mail window if
   one is open; drag a file in from a browser's download bar.
10. **An elevated Explorer** (or any program run as administrator): drag from it in. Windows
    normally refuses this from a higher level to a lower one; note what the spike shows.

Fill in the table at the end of docs/spikes/s3-ole.md, and put the console text in the page (or
beside it). Anything that did not work is a result: write what was seen.

## Files

| File | What it is |
|---|---|
| `src/lib.rs` and `rows`, `effect`, `drag`, `source`, `hdrop`, `coords` | The platform-free logic with tests: row hit test, the drop effect from the keys, the drop target's state and which rows to repaint, the drag threshold, the `CF_HDROP` bytes, device to logical px |
| `src/main.rs` | The entry; Windows only |
| `src/app.rs` | The window: `app_skeleton` with rows, the lit row, the log, the two drag modes |
| `src/ole.rs` | `OleInitialize`, the `IDropTarget`, the `IDataObject` and `IDropSource`, `DoDragDrop` |
| `src/defer.rs` | Runs a closure from the message pump, outside the host's handlers (a window subclass; stands in for a host entry) |
| `src/hooks.rs` | What the OLE callbacks tell the application, and the "frame now" handle (does nothing yet, and counts) |
| `src/proposed.rs` | **What the host does not have**, as the spike would call it, each item marked PROPOSED with its stopgap |

## Safe to run

It writes six small text files into `%TEMP%\s3-ole` and nothing else. It registers no handler,
changes no setting, installs nothing. Dragging a row out can move those six files if Explorer
decides to move; they are only test files.
