# mdfile handoff, updated 2026-12-24 (the owner takes over)

Read this first, then `CLAUDE.md` (working rules), `docs/BRIEF.md` (the owner's decisions, which win over everything) and `docs/PLAN.md` §9 (milestones and tasks).

Update the "State" section when the project checkpoint changes.

---

## 1. State

### Current handoff (2026-12-24)

On 2026-12-23 the owner asked to stop, merge what was built and take over. `main` holds what passed
on Windows. The Recycle Bin and replace did not pass, so they wait on **`claude/handover`**, which is
`main` plus those two, joined and with the conflicts resolved. Nothing exists only on a worker's machine.

**In `main` and in use:** tabs, Details, Grid with thumbnails of local pictures (#45), Tree (#44, #47),
the command palette (#43), cut and copy of files, copy path and name, and two panes in one tab. Toolkit
pin `480d3c9b` (#46).

**In `main`, not wired to the window** (nothing in mdfile moves or deletes a file yet):

- Copy, move, undo and crash recovery with the Windows adapter (#39, #40, #42): `mdfile-core/src/ops/`,
  `mdfile-win/src/ops/`. Five review rounds, clean.
- What paste and "to other pane" need from the clipboard and the split:
  [how](docs/M3-CLIPBOARD-SPLIT.md).

**On `claude/handover`, not in `main`:** Delete to the Recycle Bin (`docs/M3-RECYCLE.md` there) and
replacing a file on a conflict (`ops/replace.rs`). Both are headless.

**Not built:** M3 tasks 6 (queue, conflict sheet, Operations panel, toasts), 7 (permanent delete), paste
and "to other pane" (task 8, wait for the queue), 9 (acceptance on real drives). In M2: the
sidebar's folder tree, the key editor, rename and new folder.

### Known findings

In `main`, no high or medium finding is known to be open:

- **Unreviewed:** the fixes after the split and clipboard review (1 high: a click on an address suggestion
  reached the pane under it; 1 medium: Tree's open folders were lost; 9 low) are tested, but nobody has
  read them since.
- **Low:** closing a stuck Tree folder starts its 15 s limit only at the next input (`tree.rs`, `collapse`).
- **Low:** an older build starts without the saved tabs, and says so only on stderr, once a session
  with a split was saved.
- **Low, engine:** a move on one volume is journalled as done without asking the drive to write the rename.
  After a power cut the file can be back at its old place while the journal says it moved. The file itself is
  not at risk. `rename_durably` on `claude/handover` is the fix, unreviewed.

On `claude/handover`, from its Windows run 51447794766 (three tests failed) and the reviews:

- **High, Recycle Bin, cause unknown:** in `windows_deletes_what_is_larger_than_the_bin_and_stops_when_told`,
  with the helper's size check off, Windows reported success for the first, 10-byte file, and it was neither
  at its place nor in the bin. The engine calls that "unknown" and sends nothing more, but the file is gone.
  A guess: Windows still used older settings of that test drive. Find out before anything is wired.
- **Medium, replace:** `sweep_replacing_between_stand_in_volumes_on_the_disk` (call 3): after an undo on
  NTFS a file is back with another creation date, and the undo does not say so.
- **Medium, replace:** `a_file_of_the_job_is_not_replaced_by_another_one_of_it`: moving `x/x` up into its
  parent works on Linux, and on Windows leaves an inner file behind with "the source changed since
  planning". A guess: paths with mixed `/` and `\` are compared as text.
- **Unreviewed:** the replace fixes (1 high, 6 medium, 7 low), which also change how the engine in `main`
  renames and recovers, and the last Recycle Bin fixes.
- **Low, replace:** after "keep both" lost its name twice across two crashes, the file can be called
  `f1 (2) (2).txt` instead of `f1 (3).txt`. A replaced file's new version gets the folder's access rights.
- That run also showed that Windows stops the batch once the helper returns the error.

### Next work, in order

1. On `claude/handover`: the three findings above, an independent review, a green run, then into `main`.
   In `main`: a review of the last split and clipboard fixes.
2. Before the engine is wired, call `RtlSetProcessPlaceholderCompatibilityMode` or its thread form with
   `PHCM_EXPOSE_PLACEHOLDERS`, or Windows may hide that a file is a placeholder. With it on, folders
   that OneDrive manages are refused for the bin until there is a test for "wholly on this PC".
3. Task 6. The queue keeps one Recycle Bin helper and passes it on, carries `Outcome::untrusted_bins`
   to the next job, names `Reconciliation::sent_before()` when it offers a resume, and runs every
   job on a worker. Clean up old journals only from the abandoned ones up (`journal::standing`).
4. Tasks 7, the rest of 8, then 9. Each moved file is read up to four times: measure that in task 9.

PR #31 (thumbnail reader) is contained in #45 and can be closed. The branches `m2/*` and
`m1/browse-sidebar` are the owner's and were not touched. The other `claude/*` branches are merged or
contained in `claude/handover`.

### Questions for the owner

1. **Full bin:** mdfile refuses; Explorer deletes the oldest items for good. Keep refusing?
2. **Links to the bin:** refused for now. Allow them once a test shows that only the link goes?
3. **FAT and exFAT drives:** no bin in mdfile. Is a confirmed permanent delete enough?
4. **Replace where there is no bin:** the old file stays beside the new one until task 7. All right?
5. **Rename onto a taken name:** refuse, as now, or offer Replace?
6. **Undo of a copy whose original was edited since:** Word and many others save by putting a new file in
   the old one's place, so the copy stays, with that as the reason. Taking a file at the same path with the
   same creation date for the original would let the undo go through, at a risk: Windows gives a file made
   anew under the same name within about 15 seconds the old date.
7. **Split:** is Alt+Shift+Left/Right all right for the divider (Alt+Shift can also switch the keyboard
   language)? Hide the Type column while split, as in mockup 08?
8. **Copy path:** with quotes, as now, or plain?
9. **Thumbnails:** files over 4 MB or 4 megapixels keep the icon, which is most phone photos. Raise it? And OneDrive folders show icons only.
10. **Tree:** remember open folders across restarts? Open cloud folders and junctions on a click?
11. **Palette:** "Go to Home" opens the profile folder. Rename it? Keep recent commands and the hidden items setting across restarts?
12. **Licence:** the repository is public and has none, so nobody may reuse the code.

### What only the owner's PC can show

- OneDrive: online-only files stay online-only while browsing, in Grid and in a delete.
- A real, slow or dead share; a USB stick, exFAT, SMB copies; a killed process and a power cut.
- Cut and copy to and from Explorer, a clipboard manager, the clipboard history.
- IME, Narrator, a Turkish keyboard; the split with a mouse at 125% and 150%.
- Resizing from the left, right and bottom edges, snapping, and moving between monitors on the new pin.
- Exe size, startup and the 50 MB memory target. For the bin: access rights after a restore, the
  bin window's refresh, antivirus locks, a reboot in the middle.

### How it is checked

CI runs `test.ps1` on Windows for every branch push, with an extra NTFS and a FAT32 volume; the
run's summary names what did not run. On Linux five app tests are known to fail (the two flaky ones
`completed_selection_survives…` and `page_review_empty_refresh…`, and three Tree tests that need
Windows paths). Check lints with CI's Rust version, which is newer than most installs:
`cargo +1.100.1 clippy --locked --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings`.

**Facts the hard way** (each cost real debugging):

- The fake's crash model: `FakeFs::crash` collapses unflushed file content to
  its durable snapshot (never-flushed = EMPTY), clears journal pending + holds,
  and sets `crashed` — every later trait call fails at the door. `disarm()`
  stands in for booting the fresh process; crash-then-inspect tests MUST disarm.
  A `Copied` completion line is NOT proof the bytes survived; the reconciler
  re-proves recorded copies against live content. `FakeFs::kill` ends only the
  process: cached bytes stay visible and are not durable. `tests/interrupted.rs`
  cuts every scenario both ways at every call.
- Fingerprint formats diverge by design: fake FNV-64 (tests) vs real BCrypt
  SHA-256 over primary + named streams (format in reads.rs). Never compared
  across implementations.
- Identity is single-source per volume: `FILE_ID_INFO.VolumeSerialNumber` is NOT
  `GetVolumeInformationByHandleW`'s serial on real NTFS; WinFs uses FileIdInfo
  everywhere (u32 serial only as fallback). This build's
  `FileIdExtdDirectoryInfo` returns `.` and `..` (filtered); FileStreamInfo
  enumeration on FILES returns success forever — one call, no loop.
- `GetDiskFreeSpaceExW` rejects a FILE path (error 267) and forward slashes;
  WinFs `volume()` queries the path's mount root. Found by the equivalence suite.
- Rust coherence: ONE `impl Fs for X` total — both implementations use inherent
  `*_impl` methods + a delegating impl (WinFs's lives in `ops/mod.rs`).
- Journal/undo alignment: record step indices index the Plan record's step list;
  resume writes PLANNED names into its fresh Plan record, re-journals
  `Retargeted` lines first, executes the retargeted `working` steps. A retarget is
  one file's, or a folder's with everything in it (`plan::retarget_from`; the runner,
  recovery, undo and the tests all use it). Keep-both
  rewrites keep a step's parent identity when only its own name moved, and never
  join an empty tail (trailing-separator bug — keep the guard).
- Something answering at a path is not proof of a second copy: a junction can lead
  back to the same file. `fs::same_file` decides, and in doubt nothing is deleted.
- A resume's own journal counts only once the old one names it in `TakenOver`
  (`journal::standing`). Recovery and undo both ask.
- A line cut only before its line end counts as torn, and stays so: `hand_over` ends it with
  ` cut`, or the next line would complete it.
- The fake's name lookup is ASCII-case-insensitive: a case-variant path
  answering with the source's identity does NOT mean a case-only rename executed.
- Engine ordering: flush before every destructive step; a dead journal stops
  destructive work at the next boundary; unflushed batched `Copied` lines turn
  uncertain on flush failure; `Done{completed:true}` is only written durably
  when the claim is true.
- Tests: `cargo test --locked --workspace` (NEVER bare `-p mdfile-core` or
  `-p mdfile-win` — toolkit windows-sys feature unification breaks
  mdshared-app); filters are crate-relative (`ops::fault`, `ops::reads`,
  `recovery::`, ...). `test.ps1` wants `MDFILE_NO_STATE=1`,
  `MDFILE_SKIP_NET_TESTS=1`, `MDFILE_SKIP_DISCOVERY=1`, Cargo offline. Cargo
  defaults only. Parallel builders share the cargo lock — stagger verification
  runs; kill orphaned `mdfile_win-*.exe` test processes if the cache wedges.
- Machine shape (owner's PC, Windows build 10.0.26300): C: system (temp
  fixtures), D: a 2 TB data volume (the cross-volume real leg picks the first
  non-temp volume), E:/F:/R:/Y:/Z: also present. POSIX delete works here; the
  delete-on-close fallback is unreachable and untested (task 9's matrix).

### History: M0-M2 (through 2026-12-20)

**Update (2026-12-20):** the main Claude Code session has the project back and the outside agents
have stopped. The owner approved merging M0, M1 and the finished M2 work; all of it goes into `main`
through #35. `d32b55e` passed the full serial Windows gate through `windows-ci` (mdfile is now
registered there). Branch new work from `main`. **2026-12-23:** the note that stood here about
uncommitted work in the `m2-*` worktrees is outdated (the owner's word). The palette, the live Tree
and Grid thumbnails were finished from the pushed branches and are in `main` through #43, #44 and
#45.

## 2. Workflow the owner expects

1. **One task, one branch, one worktree, one PR.**
   - **mdfile:** branch from the task's dependency. Put the worktree under `C:\Users\kaank\Desktop\mdfile\.claude\worktrees\<m1-NN-name>`, which is excluded locally through `.git/info/exclude`.
   - **Toolkit:** branch from `origin/main`. Put the worktree under `C:\Users\kaank\Desktop\markdown-editor-ai\mds-wt\<mdfile-name>`.
   - Never create worktrees anywhere else, and never inside `ref/`.
2. **Build, then get an independent review before anything is pushed.** The reviewer must be a separate agent or model from the builder, and must not edit. Fix every high and medium finding, then have the same reviewer re-check until it says ready. Low findings may stay if the PR says so.
3. **Push and open a PR only after the review says ready.** Never merge without the owner's explicit approval for that PR. The pending approval above is the only one.
4. **Don't trust "it passed" without checking.** Re-run the gate yourself before pushing: `test.ps1` for mdfile, the commands below for the toolkit.
5. **Write the PR description in the house form.** That means: what it does, what was run (and on what OS), what was *not* run, who wrote it and who reviewed it, how many rounds, and any open low findings. For the toolkit, also fill the PR template's docs checklist.

### The toolkit gate (Windows, cargo's default build directory)

```
cargo fmt --all --check
cargo clippy --release --workspace --all-targets -- -D warnings
cargo clippy --release -p mdshared-ui --all-targets --features recycle,media-session,notify,a11y,host,term,layers -- -D warnings
cargo clippy --release -p mdshared-ui --all-targets --features host -- -D warnings
cargo clippy --release -p mdshared-md-preview --features server --all-targets -- -D warnings
cargo clippy --release -p mdshared-app --no-default-features --all-targets -- -D warnings
bash .github/scripts/check-catalogue.sh
bash .github/scripts/check-unsafe.sh
PR_BODY="" bash .github/scripts/check-changes-entry.sh origin/main   # run after committing
```

Run the tests for the module you touched, too. The renderer golden test (`mdshared-md-render --test golden`) fails unless `MDV_ENGINE` points at the checkout's engine. That's known and unrelated. `jq` isn't installed here, so `check-app-docs.sh` can't run; say so in the PR.

---

## 3. Docs: what each change must update

### Toolkit PRs (read `AGENTS.md` and `docs/PORTING.md` in the toolkit first)

- **Public API is additive only.** Existing functions keep their exact results, including on odd inputs (NaN, zero, negative). Prove it against a verbatim copy of the old code, not by calling the old function through the new one.
- **`docs/CHANGES.md`:** one entry at the top of `## Changes`, under today's `### YYYY-MM-DD`, **in exactly this form**, or the `changes-entry` CI check fails:
  `` - `<merge>` **mdshared-xxx** what an application gains ... **[opt-in: how to turn it on]** [Feature note](features/<note>.md). ``
  A PR with no app-visible change writes "No app-visible change" in its description instead.
- **The other docs:**
  - `docs/features/<item>.md` and its line in `docs/FEATURES.md`;
  - `docs/CATALOGUE.md`, including the "I want to …" index;
  - the `docs/ROADMAP.md` row;
  - `docs/PORTING.md` only if a rule for apps changed.
- **The feature note must not claim** Linux or macOS were verified unless they were run. Cross-clippy only counts as "compile-checked".
- **Files stay under 1,000 lines.** Split modules and tests rather than grow past that.
- **Commits:** the subject is `<crate or area>: <what, in plain words>`. The body says what was run and what wasn't. The message ends with a `Co-Authored-By:` trailer naming the model that wrote it (per AGENTS.md), and your session line if your tool adds one.

### mdfile PRs

- **`docs/PLAN.md`:**
  - update the task's row in §9 ("M1 broken into tasks");
  - add a §6 toolkit item if the task needs a new toolkit change;
  - a toolkit item shared with Inbound gets a line in §6's "Shared with Inbound".
- **`docs/BRIEF.md`:** only for an owner decision. Add a dated row recording what the owner chose. Never write your own recommendation there as a decision.
- **`CLAUDE.md`:** keep the status line and the "Where things stand" table true for the branch you're on, and keep the toolkit pin noted there in step with `Cargo.toml`.
- **Toolkit pin:** pin by git rev. While a toolkit PR is unmerged, pin its branch commit and say so in the PR, then move to `main` once it merges. Read the toolkit's `docs/CHANGES.md` every time the pin moves.
- **Module docs:** state known gaps honestly, e.g. "final sort still on the window thread until task 5".
- **Spike result pages** (`docs/spikes/`): record what was run and what wasn't, the Windows version and the display scale.

---

## 4. Rules (hard)

- **Never merge a PR** without the owner's explicit approval for it.
- **Never push or post from a review job.** Reviewers must not edit, commit, push, comment or post. Codex workers have the owner's GitHub sign-in, so tell them this in the prompt.
- **Cargo:**
  - Use cargo's default build directories. Never set `CARGO_TARGET_DIR`, `--target-dir`, or `build.target-dir`/`build.build-dir`.
  - Never share one target folder between worktrees.
  - Don't raise `jobs` or turn on full debug info.
- **Never edit, build or run cargo inside `ref/`.** Those are read-only reference clones.
- **No synthetic input on the owner's desktop.** No simulated clicks or keys.
- **Elevation only where the owner approved it.**
- **Leave Google Drive alone.** Its shell extension stalls context menus on this PC, and that's known.
- **Ask before downloading anything new.** Tools, installers and rustup targets all count.
- **Cleanups:** do them without asking and report what you removed. That covers temp files, leftover test data, merged worktrees (`git worktree remove`, then `git worktree prune`) and scheduled tasks. Still look before deleting, and keep anything a later task needs, such as `s8-data`. Never delete uncommitted or unpushed work.
- **Commit only when the task calls for it,** on the task's branch, never on `main`.
- **Outputs stay local or in these private repos.** Publish nothing elsewhere.

---

## 5. Leave it like this when you hand back

- Every branch you touched is either pushed with an open PR that passed review and its gate, or left clean with a note here saying what's unfinished.
- No uncommitted changes in any worktree you used, except those already listed in §1. No stray worktrees outside the two locations.
- The "State" section of this file is updated: new PRs, what merged, what's running, what's blocked.
- `CLAUDE.md` status matches reality on the branch that will merge next.
- Anything that needs the owner's decision is listed as a question, not decided.
