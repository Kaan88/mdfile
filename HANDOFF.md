# mdfile handoff, updated 2026-12-21 (M3 tasks 1-3 checkpoint)

This is for any agent picking up mdfile or its toolkit work while the main Claude Code session is away. Read it in full before you change anything. Then read `CLAUDE.md` (working rules), `docs/BRIEF.md` (the owner's decisions, which win over everything) and `docs/PLAN.md` §6 and §9 (toolkit items and M1 tasks) on `m1/09-net`.

Update the "State" section when the project checkpoint changes.

---

## 1. State

**Update (2026-12-21):** M3 is three tasks deep. Everything below the "M3
checkpoint" block is M0-M2 history, kept for context.

### M3 checkpoint (2026-12-21, the current handoff)

| Tree | Branch | State |
|---|---|---|
| `C:\Users\kaank\Desktop\mdfile-z` (main checkout) | `m3/02-crash-recovery`, tip `af3fce9`, **pushed** | M3 task 2, crash recovery (`ops/recover.rs` + `Engine::resume` + sweeps). GLM-5.4 (low) review round 2: **READY**, residual MEDIUMs recorded as follow-ups in the branch's CLAUDE.md. Gate: fmt, clippy `-D warnings`, 593 tests, 0 failed. No PR yet. |
| same tree | `m3/01-ops-fake-core` | M3 task 1, the F3 engine core on the fake. **PR #39 open**, owner not yet merged. Tasks 2 and 3 stack on it (`2e86a03`). |
| none | `claude/m3-file-operations-tlzx1e` | M3 task 3, the real Windows adapter over `Fs` (`crates/mdfile-win/src/ops/`), merged from `m3/03-win-fs-adapter` with its review findings fixed. Windows tests run in CI (`.github/workflows/ci.yml`). Needs a new review. |
| none | `claude/m3-recycle` | M3 task 5, the Recycle Bin through the helper process, headless, stacked on task 3: [docs/M3-RECYCLE.md](docs/M3-RECYCLE.md). Two reviews, all findings fixed. Its Windows tests have run in part and not yet green: the Actions budget was spent on 2026-12-23. Needs a green run and a third review. |

The owner approved pushing exactly these two branches on 2026-12-21. Opening PRs
beyond #39, pushing anything else, and every merge still need the owner's word.

**Next work, in order:**

1. Review task 3 again. Its round 1 findings and task 2's two follow-ups are
   fixed on `claude/m3-file-operations-tlzx1e`, and so are the findings of a review
   of the engine and the adapter together, of a second and of a third one (2026-12-23;
   its tests are `tests/claims.rs`). The moves between two real
   volumes and the FAT checks need volumes of their own. CI attaches them; elsewhere
   `MDFILE_TEST_SECOND_VOLUME` and `MDFILE_TEST_FAT_VOLUME` each name a folder on
   one. Without them those tests print a line that starts with "skipping".
2. Before the engine is wired to the window, call
   `RtlSetProcessPlaceholderCompatibilityMode` or its thread form with
   `PHCM_EXPOSE_PLACEHOLDERS`, or Windows may hide that a file is a placeholder.
3. PRs: #39 awaits the owner's merge; task-2/task-3 PRs await the owner's word.
4. Then PLAN §9 M3. Task 5 (Recycle Bin, `claude/m3-recycle`) and task 4 (replace,
   `claude/m3-replace`, stacked on it) are built headless. Task 4 still needs its
   review and its first Windows run: the sweeps on NTFS, on a second volume and on
   FAT, and `a_replaced_file_goes_to_the_bin_and_comes_back`. Tasks 6-9 are next:
   the queue with the conflict sheet, permanent delete (also of a replaced file
   where there is no bin), clipboard, real-filesystem acceptance.

**How reviews were run** (recreate the pattern): builders are `general-purpose`
subagents with exact API contracts; the independent reviewer is **GLM-5.4 at
reasoning level low**, created via CreateSession in project "mdfile"
(projectId `9f0ab650-447f-4328-a385-ad5078a1b594`), with a read-only brief:
scope the exact commit range, state the PLAN section, forbid
edits/commits/pushes/posts/builds, demand numbered HIGH/MEDIUM/LOW findings with
file:line and a final READY/NOT READY verdict. Sessions sometimes die mid-loop
(`proto.sessionNotFound` on SendToSession) — recreate with the round's summary.
Loop until READY; small post-verdict findings get fixed and recorded, larger
ones become recorded follow-ups.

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

**Open owner decisions:** anything from PLAN §10 pulled forward, and one about undoing a copy
whose original was edited since. Word and many other programs save by putting a new file in the
old one's place; the copy then stays, with that as the reason. Taking a file at the same path
with the same creation date for the edited original would let that undo go through, at a risk:
Windows gives a file made anew under the same name within about 15 seconds the old date.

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
