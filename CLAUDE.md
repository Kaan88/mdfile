# mdfile: working notes for agents

A file manager to replace Windows Explorer, built on markdown-shared-rs. **Status (2026-12-13):
M0 under way on the owner's Windows PC, on the local branch `m0-windows` (see below). The owner
approved S3, S4, S5, S6, S7 and S8 on this PC on 2026-12-13; S1 and S2 wait ("not now").**

## Read first

1. `docs/BRIEF.md`: the owner's decisions. They win over everything else, the plan included.
2. `docs/PLAN.md`: the plan the build starts from. §9 holds the milestones and the spikes S1–S8,
   and §10 the owner's answers (none are open).
3. As needed: `docs/research/COMPARISON.md` (why each disputed choice went the way it did), the
   two research reports, and the mockups (`docs/mockups/index.html`, opened locally in a browser).
4. For a spike: its result page in `docs/spikes/` and its `README.md` in `spikes/<sN-name>/`. Both
   are on `m0-windows` (which merges every spike branch) until it is merged into `main`.

## Where things stand

Every spike is throwaway code in `spikes/<sN-name>/` with a one-page result in `docs/spikes/`.
Each pins the toolkit by git to `745a07306ab5717c1e06f831bb4e309eddabc6df` (`745a073`) and builds
with cargo's defaults.

| Spike | State | Pull request(s) | Where it runs |
|---|---|---|---|
| S6 several windows | **Done** (Linux; Windows side read, not run). One loop runs several windows; W1b sized: toolkit L, mdfile M | Kaan88/mdfile#1 | Linux done; nothing more needed for M0 |
| S8 lean baseline | Harness ready, Linux dry run done; **Windows numbers missing** | #2, fixes in #7 (into #2) | Owner's PC |
| S4 merged menu | Prepared, not run; Win32 code never compiled | #4 | Owner's PC (reads menus only; invokes only on `s4-test*` files) |
| S3 OLE drag and drop | Prepared, not run; Win32 code never compiled. A toolkit patch, `Cx::run_modal`, for the drag out | #3; fixes in #5 (into #3); `run_modal` in #6 (into #3); review fixes for #6 in #8 (into #6) | Owner's PC |
| S7 Recycle Bin and Quick access pins | Not started | — | Owner's PC; go-ahead given 2026-12-13 (puts test files in the bin, pins a test folder) |
| S5 index service | Not started | — | Owner's PC; go-ahead given 2026-12-13 (installs a throwaway service, one UAC prompt the owner approves, removed afterwards) |
| S1 handler registry keys, S2 "show in folder" | Not started | — | **A Windows 11 VM only**. VirtualBox VMs exist; the owner said "not now" (2026-12-13) |

**Done on Linux (2026-12-12, branch `claude/project-thread-tg07lj`, commit `3717696`):** S8's
headless half, S5's portable half, S6 by reading the host, and S3 reading notes. That work was
done without knowing about the PRs below, so S3, S6 and S8 each have two pages for now; the
Windows run of each spike folds them into one. Results and the findings that bear on PLAN.md are
in `docs/spikes/README.md`.

**Integration branch `m0-windows` (local, 2026-12-13, owner's choice):** made from `3717696`,
then PRs #1–#9 merged in the order below (only `.gitignore` and this file conflicted). The
Windows runs happen here, not on the separate spike branches.

**Merge order** (the owner reviews and merges): #8 into #6; #5 and #6 into #3 (they touch
different files); #7 into #2; then #1, #2, #3, #4 into `main`. Each of #1–#4 adds
`spikes/*/target/` to `.gitignore` in its own spelling, so every one after the first has a
one-line conflict there.

**Decisions waiting for the owner** (not yet written into PLAN.md):

- From S6: start the toolkit half of W1b alongside M4 or M5 instead of at the start of M6; and from
  M1 on keep process state (queue, journal, history, settings) apart from window state (tabs,
  panes), in a map by window key.
- From S8 (decide after the Windows numbers): `Listing::set_entries` takes about 270–320 ms on the
  UI thread for 100,000 entries (move the sort to the worker; likely M1 task 5); a plain
  100,000-row list is about 54 MiB private, over the 50 MB row; no target yet for the time to show
  a 100,000-entry list (about 0.9 s on Linux); the Linux exe is 6.85 MB against 6 MB.
- From S4: five open questions, in `docs/spikes/s4-menu.md`.

Any spike that fails changes PLAN.md before code depends on it.

## Windows handoff

For the session that runs on the owner's PC. None of the `cfg(windows)` code has ever been
compiled (the Linux sessions did not cross-compile), so **expect small compile fixes on the first
build of each spike**: fix them on the spike's branch and say so in its result page.

**Set-up.** Check out the branch of the spike (or `main` once merged). Rust's MSVC toolchain and
cargo's defaults: never `--target`, never a custom target or build directory. The spikes fetch the
toolkit by git, so they do not need `ref/`. Only the S3 patched run needs a toolkit checkout, and
it goes outside `ref/` (a scratch clone at `745a073`).

**Order:** S8 first (least Windows-only code, a quick check of the build set-up), then S4, then S3.

1. **S8** (`claude/m0-s8-lean`, after #7). Steps in `spikes/s8-lean/README.md`:
   `cargo build --release`, then `run-windows.ps1 -Mode Warm`; `-Mode Flushed` needs RAMMap;
   `-Mode AfterReboot` is one start per boot, five boots, only if the owner wants it. Fill the
   Windows columns of the table in `docs/spikes/s8-lean.md`, then restate the section 1 targets
   if needed (the owner decides).
2. **S4** (`claude/m0-s4-menu`). Steps in `spikes/s4-menu/README.md`: `cargo test`,
   `cargo build --release`, copy `samples.example.txt` to `samples.txt` with real paths (it is
   gitignored: personal paths stay off GitHub), then `driver tree`, `invoke` (only on
   `s4-test*` files), `stall`, `crash`, `popup`. Fill the tables in `docs/spikes/s4-menu.md`
   and answer its open questions where the run shows the answer.
3. **S3** (`claude/m0-s3-ole`, after #5, #6 and #8). Steps in `spikes/s3-ole/README.md`. Two runs:
   - first with the spike as it is (its own `defer.rs`): `cargo run`, then `cargo run -- --inline`
     as the baseline;
   - then with the toolkit patch: apply `spikes/s3-ole/host-patch/run-modal.patch` to a scratch
     clone of the toolkit at `745a073`, point the spike's `mdshared-ui` at it with `path = ...`,
     move `Mode::Deferred` onto `cx.run_modal` and remove every `frame_please`.

   Way 1 holds only if all five conditions of `docs/spikes/s3-drag-out.md` §4 are seen. When
   dragging out to Explorer, hold Ctrl to copy: a plain drag on the same drive moves the test
   files out of `%TEMP%\s3-ole` (they are recreated at each start).

Record in each result page what was run and what was not, with the Windows version and the
display scale. Results go on `m0-windows`; the owner decides when it is pushed or merged.

## Rules

- `ref/` holds read-only shallow clones for reference. It is gitignored, so recreate it if it's
  missing: `git clone --depth 1 https://github.com/Kaan88/<name> ref/<name>` for
  `markdown-shared-rs`, `sprawl` and `markdown-viewer-rs` (all public). For the toolkit, fetch
  and check out the pin: `git -C ref/markdown-shared-rs fetch --depth 400 origin main` then
  `git -C ref/markdown-shared-rs checkout 745a073`. Never edit, build or run cargo inside `ref/`.
- The toolkit was read at commit `745a073`. Pin mdfile to a commit, and read the toolkit's
  `docs/CHANGES.md` when moving the pin. The 21 commits after it on the toolkit's `main` (to
  `fedb3f2`, checked 2026-12-10) are macOS and Linux composition layers only.
- Cargo: use the defaults. Never set a custom target or build directory (the user's global
  CLAUDE.md explains why).
- How work was run so far: the owner's workers (`cc-fable` for research and design,
  `gpt-6.2-astra` as the independent second opinion), coordinated from the main session; in
  M0, Opus and Sonnet subagents, one branch and one pull request per spike, reviewed by the
  owner. Astra has the owner's GitHub sign-in: always tell it not to push or post.
- Subagents with their own worktrees: start them from the mdfile checkout, never from inside
  `ref/` (a worktree is made from the current directory's repository).
- Outputs stay local or in this private repo. Publish nothing elsewhere without asking.
- Commit only when asked; branch off `main` for code work. Open pull requests for the owner to
  review; never merge them.
- M0 on Windows (2026-12-13): the owner asked for `gpt-6.2-sol` workers at effort high to run the
  spikes, and `gpt-6.2-sol` at effort high to review them. Sol has the owner's GitHub sign-in:
  always tell it not to push, post or comment.
