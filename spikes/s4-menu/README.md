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
- `driver fixture` creates a fresh marked directory under `%TEMP%`. The helper accepts
  invocation only on a regular, single-link `s4-test*` file directly in that run's fixture.
  It checks the resolved path and rejects reparse points in the fixture path. The verb
  allowlist is Properties, Open on `.txt`, and 7-Zip ZS Test archive on `.zip` or `.7z`.
- `driver popup` reports the selection. The optional `--invoke` uses the same fixture and
  canonical-verb checks. Leave it off for the owner popup checks below.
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

2. **Test files** (for steps 5 to 7 only):

   ```powershell
   $driver = '.\target\release\driver.exe'
   $test = & $driver fixture
   if ($LASTEXITCODE -ne 0) { throw 'S4 fixture creation failed' }
   $t = Split-Path -LiteralPath $test
   Compress-Archive -LiteralPath $test -DestinationPath "$t\s4-test.zip"
   ```

3. **The 20 samples.** Copy `samples.example.txt` to `samples.txt` and put in one real file of
   each type from this PC (any file will do; nothing is run on them). Then:

   ```powershell
   .\target\release\driver.exe tree --list samples.txt --json s4-run.json --icons-dir s4-icons > s4-tree.txt
   .\target\release\driver.exe tree --list samples.txt --extended --quiet > s4-extended.txt
   .\target\release\driver.exe tree --together "$env:USERPROFILE\Pictures\a.jpg" "$env:USERPROFILE\Pictures\b.jpg" "$env:USERPROFILE\Pictures\c.jpg"
   ```

   `s4-tree.txt` holds each tree and, at the end, the table and the medians. Each path gets a
   fresh helper. "First click" is the driver's measured time from before helper spawn through
   receipt of the first tree. "Cold" is the build in that helper, and "warm" is five more
   builds of the same menu. `--one-helper` keeps one helper for all paths.

4. **Classic menu comparison.** The read-only probe obtains the selection's `IContextMenu`
   through a hidden `IExplorerBrowser` shell view. It opens no popup. The second command
   compares the root of the regular tree immediately before and after `WM_INITMENUPOPUP`.

   ```powershell
   .\target\release\driver.exe tree --list samples.txt --helper-arg --explorer-view --helper-arg --init-root --runs 0 > s4-explorer-tree.txt
   .\target\release\driver.exe tree --list samples.txt --helper-arg --init-root --runs 0 --quiet > s4-root.txt
   ```

   Compare labels, enabled and checked states, and submenu contents with `s4-tree.txt`. An
   interactive check of Explorer's **Show more options** also covers Explorer's own frame and
   rendering. Record unavailable comparisons and inspect a few exported icons in `s4-icons\`.
   The PNG names record inferred alpha. 32-bit pixels with ambiguous alpha keep their original
   channel values.

5. **Invoke by id**, on the test files only. The driver keeps the helper 20 s afterwards
   (`--wait-s`), because some commands' windows live in the helper's process.

   ```powershell
   .\target\release\driver.exe invoke --verb open "$t\s4-test.txt"
   .\target\release\driver.exe invoke --verb properties "$t\s4-test.txt"
   .\target\release\driver.exe invoke --verb SevenZipZSTest "$t\s4-test.zip"
   ```

   Use Open only with a known benign association and close any window created by the test.
   The last command is 7-Zip ZS's Test archive. Confirm the verb in the ZIP tree if the installed
   version differs. Record whether each command worked and whether its window survived the
   helper's exit at the end of `--wait-s`.

6. **Stall and crash** in the middle of a build:

   ```powershell
   .\target\release\driver.exe stall "$t\s4-test.txt"
   .\target\release\driver.exe crash "$t\s4-test.txt"
   ```

   Each prints four numbered lines: killed (or seen dead) at the deadline, old process gone, new
   helper ready in N ms, next build answered.

7. **The fallback popup.**

   Use the disposable text fixture from step 2. Run one mode at a time.

   ```powershell
   & $driver popup $test
   & $driver popup --foreign-owner $test
   ```

   A window opens. Right-click in it (and press Shift+F10 / the Menu key) and check, for both
   variants:

   - **Focus:** the popup takes the keyboard at once (arrows move, letters jump to entries).
   - **Keyboard:** Up/Down, Right into a submenu, Left out, Enter, Esc.
   - **Dismissal:** Esc; a click outside the popup (on the window, on the desktop, on another
     app); Alt+Tab. After each, is the main window active again (the console log says)?
   - **Submenus:** Send to, Open with, 7-Zip open and are filled; owner-drawn entries are drawn.
   - Press **K** while a popup is open: does the popup go, does the window stay usable?
   - With the popup closed, press **S** to stall its build and drag the stand-in. At 2 s its
     title should say **Windows menu unavailable**, and the log should show the helper was killed.
     **R** restarts the helper.

   Close both stand-ins before removing the fixture.

   ```powershell
   Remove-Item -LiteralPath $test,"$t\s4-test.zip","$t\.s4-fixture"
   Remove-Item -LiteralPath $t
   ```

8. **Memory.** The table's "Δ private KB" is the helper's private bytes after the cold build
   minus before it; the startup line gives the helper's size at rest.

Paste the table, the medians, and the answers into `docs/spikes/s4-menu.md`, and change its
status to "run".

## On Linux (or anywhere)

```sh
cargo test                     # tree, fixture checks, protocol, pixels, deadlines, and real pipe tests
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
| `src/win/*.rs`, `src/bin/helper.rs` (Windows half), `process_alive` on Windows | Windows | Compiled and exercised for the shell reads, invocation and recovery checks. See [the result page](../../docs/spikes/s4-menu.md). |
| `driver popup` | Windows | Compiled only. Native popup interaction is pending with the owner. |
