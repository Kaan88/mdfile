# Spike S4: the merged context menu (throwaway)

PLAN.md §9, S4: read the shell's context menu **in a second process** as a tree (text, state,
verb, icon pixels, submenus filled on demand), invoke by id, count what cannot be read, time it;
then the fallback: the native popup shown by the helper over a main window; stall and kill the
helper mid-build. The result goes in `docs/spikes/s4-menu.md`.

Two programs:

- `helper.exe`: the `--shell-host` stand-in. Binds the paths, `GetUIObjectOf(IContextMenu)`,
  `QueryContextMenu` into a menu it never shows, walks it, fills a submenu when asked
  (`WM_INITMENUPOPUP` through `IContextMenu3`/`2`), invokes by id, shows the native popup
  (`TrackPopupMenuEx`) as the fallback. JSON lines on stdin/stdout, each prefixed `@s4 `.
- `driver.exe`: starts the helper, applies the deadlines (2 s for a build or a submenu, then the
  helper is killed; an invoke is never killed, only reported slow), prints the trees, the table
  and the timings. `driver popup` opens a plain window standing in for mdfile's.

`fakehelper` is a stand-in helper with canned menus: the tests drive the real driver code
against it, on any platform.

## Safety

- `driver tree`, `stall` and `crash` **only read menus**. Building a menu loads the shell
  extensions into `helper.exe`, as a right-click in Explorer loads them into Explorer; nothing
  is run. The stall and crash are test hooks inside the helper, not in any extension.
- `driver invoke` runs one entry and refuses any file whose name does not start with `s4-test`.
  Use only the test files made below, and only the entries listed in step 5.
- `driver popup` reports what you choose and runs nothing, unless `--invoke` is given (also only
  for `s4-test*` files). Do not pick Delete, Rename or anything that changes files other than the
  test files.
- Nothing is installed and no registry value is written. Delete the `s4-*` files and the folder
  when done.

## Steps on Windows (the owner's PC)

PowerShell, from the repository's folder. Needs Rust with the MSVC toolchain (as for mdview).

1. **Build and test.** Cargo defaults, no target or build directory.

   ```powershell
   cd spikes\s4-menu
   cargo test
   cargo build --release
   ```

   If the build fails in `src\win\`, that code has never been compiled (it was written on Linux):
   fix it, and note each fix in the result page.

2. **Test files** (for steps 5 to 7 only):

   ```powershell
   $t = "$env:USERPROFILE\Desktop\s4"; New-Item -ItemType Directory -Force $t | Out-Null
   "hello" | Set-Content "$t\s4-test.txt"
   Compress-Archive -Force "$t\s4-test.txt" "$t\s4-test.zip"
   ```

3. **The 20 samples.** Copy `samples.example.txt` to `samples.txt` and put in one real file of
   each type from this PC (any file will do; nothing is run on them). Then:

   ```powershell
   .\target\release\driver.exe tree --list samples.txt --json s4-run.json --icons-dir s4-icons > s4-tree.txt
   .\target\release\driver.exe tree --list samples.txt --extended --quiet > s4-extended.txt
   .\target\release\driver.exe tree --together "$env:USERPROFILE\Pictures\a.jpg" "$env:USERPROFILE\Pictures\b.jpg" "$env:USERPROFILE\Pictures\c.jpg"
   ```

   `s4-tree.txt` holds each tree and, at the end, the table and the medians. Each path gets a
   fresh helper, so "cold" is a first right-click after the helper starts; "warm" is 5 more
   builds of the same menu. `--one-helper` keeps one helper for all paths.

4. **Wrong entries.** For each sample, right-click it in Explorer, choose **Show more options**
   (Windows 11's short menu is a different thing; the helper reads the classic one) and compare
   with its tree in `s4-tree.txt`: missing entries, extra entries, wrong text, wrong
   enabled/disabled, wrong submenu contents. Put the count in the table's "Wrong" column and the
   details under it. Look at a few icons in `s4-icons\` (the file name ends with the alpha kind
   that was guessed).

5. **Invoke by id**, on the test files only. The driver keeps the helper 20 s afterwards
   (`--wait-s`), because some commands' windows live in the helper's process.

   ```powershell
   .\target\release\driver.exe invoke --verb open "$t\s4-test.txt"
   .\target\release\driver.exe invoke --verb properties "$t\s4-test.txt"
   .\target\release\driver.exe invoke --label "Compressed (zipped) folder" "$t\s4-test.txt"
   ```

   And, if 7-Zip is installed, an entry inside its submenu, e.g.
   `--label "Add to ""s4-test.7z"""` (the exact label is in the tree). Note for each: did it work,
   and did its window survive the helper's exit at the end of `--wait-s`?

6. **Stall and crash** in the middle of a build:

   ```powershell
   .\target\release\driver.exe stall "$t\s4-test.txt"
   .\target\release\driver.exe crash "$t\s4-test.txt"
   ```

   Each prints four numbered lines: killed (or seen dead) at the deadline, old process gone, new
   helper ready in N ms, next build answered.

7. **The fallback popup.**

   ```powershell
   .\target\release\driver.exe popup "$t\s4-test.txt"
   .\target\release\driver.exe popup --foreign-owner "$t\s4-test.txt"
   ```

   A window opens. Right-click in it (and press Shift+F10 / the Menu key) and check, for both
   variants:

   - **Focus:** the popup takes the keyboard at once (arrows move, letters jump to entries).
   - **Keyboard:** Up/Down, Right into a submenu, Left out, Enter, Esc.
   - **Dismissal:** Esc; a click outside the popup (on the window, on the desktop, on another
     app); Alt+Tab. After each, is the main window active again (the console log says)?
   - **Submenus:** Send to, Open with, 7-Zip open and are filled; owner-drawn entries are drawn.
   - Press **K** while a popup is open: does the popup go, does the window stay usable?
   - Press **S**: a stalled build; within 2 s the log must say the helper was killed, and the
     window must stay draggable meanwhile. **R** restarts the helper.

8. **Memory.** The table's "Δ private KB" is the helper's private bytes after the cold build
   minus before it; the startup line gives the helper's size at rest.

Paste the table, the medians, and the answers into `docs/spikes/s4-menu.md`, and change its
status to "run".

## On Linux (or anywhere)

```sh
cargo test                     # 47 tests: tree, protocol, pixels, deadlines, and the driver against fakehelper
cargo run --bin driver -- --helper target/debug/fakehelper tree 'C:\t\a.zip'
```

## Files

| File | Platform | Checked |
|---|---|---|
| `src/tree.rs` | any | unit tests: flags → kinds, labels, counts, fill-by-path, find, render, JSON |
| `src/pixels.rs` | any | unit tests: BGRA → RGBA, alpha kinds, rows, PNG |
| `src/b64.rs`, `src/protocol.rs` | any | unit tests |
| `src/watch.rs` | any | unit tests: kill at the deadline, invoke never killed |
| `src/session.rs`, `src/fake.rs`, `src/bin/driver.rs`, `src/bin/fakehelper.rs` | any | integration tests (`tests/fake_helper.rs`): real processes, a stalled helper killed, a crash noticed, chatter on stdout ignored |
| `src/win/*.rs`, `src/bin/helper.rs` (Windows half), `driver popup`, `process_alive` on Windows | Windows | **never compiled**: written on Linux, every call checked by hand against the `windows` 0.62.2 source; the shell calls follow Sprawl's `shellmenu.rs` |
