# mdfile handoff, 2026-12-14 (evening)

This is for any agent picking up mdfile or its toolkit work while the main Claude Code session is away. Read it in full before you change anything. Then read `CLAUDE.md` (working rules), `docs/BRIEF.md` (the owner's decisions, which win over everything) and `docs/PLAN.md` §6 and §9 (toolkit items and M1 tasks) on `m1/09-net`.

Update the "State" section when the project checkpoint changes.

---

## 1. State

### mdfile (`Kaan88/mdfile`, checkout `C:\Users\kaank\Desktop\mdfile`)

**Update (2026-12-20):** the main Claude Code session has the project back and the outside agents
have stopped. The owner approved merging M0, M1 and the finished M2 work; all of it goes into `main`
through #35. `d32b55e` passed the full serial Windows gate through `windows-ci` (mdfile is now
registered there). Branch new work from `main`. `m2-tree-runtime`, `m2-tree-snapshot` and
`m2-tree-projection` hold uncommitted work from 2026-12-18: the owner asked to wait before anyone
continues it. The command palette no longer waits: on 2026-12-23 the owner had it finished from the
pushed `m2/command-palette`, and it goes into `main` with `docs/M2-PALETTE.md`. The stack and worktree tables below are history.

**Current handoff (2026-12-16):** The desktop M2 preview is `0894f15`
([PR #35](https://github.com/Kaan88/mdfile/pull/35)); live tabs, lazy restore,
Grid and Details are wired. The `m2/integrated` candidate at `d32b55e` adds
status-bar view buttons and contains the headless Tree projection and renderer.
It passed 482 default and 493 measurement-enabled headless tests, independent
review and an isolated 48-file release startup smoke. The full serial Windows
gate did not start while other builds were active; the desktop still runs
`0894f15`. The live Tree branch controller (`m2/tree-runtime`) is separate
work in progress. Neon performs
delegated work and independent reviews at the owner's request. Live photo
thumbnails remain disabled pending placeholder and scan-identity guarantees.
M1's new warm campaign (`m1-72810b9-20261216-750fc02f`) completed all 65 runs:
29/30 joint startup at 1,000 entries, 30/30 complete within 300 ms at
100,000 entries, 5/5 scroll. Cargo activity was observed; this remains a
diagnostic. Ten cold starts are still outstanding. See `docs/measurements/m1.md`
on `m1/integrated` for the measured numbers.

The raw desktop S8 after-reboot sample `20261214-124654-021-6c05f65a`
is retained for diagnosis. The recorded uptime was 908.6 minutes, so it
does not count toward the cold-start series.

All pull requests are open and unmerged. They're stacked: each one's base is the branch above it.

**Stack repaired 2026-12-15.** Propagated #11's `64ea5b7` and `378d493` through #12 `af7532e`, #13 `ea0245a` and #14 `354ac00`. All three now include item 19, Shared with Inbound and the narrowed COM rule. Windows `test.ps1` passed on each (31, 58 and 76 tests respectively), independent sync review ready, pushed atomically.

**Owner direction 2026-12-15:** follow the mockups almost down to the pixel. Use `docs/mockups/index.html`, `kit.css` and `kit.js` (Look A, drawn icons); compare actual renders at 1280×800, 1:1. Matching skin constants alone does not verify rendered fidelity.

**Active 2026-12-15:** owner requested separate sessions toward 1.0 and granted commit and merge discretion, superseding the earlier owner approval list below. Keep review and CI gates. Builders own separate worktrees: `m1-08-pathbar` (mdfile task 8, based on `m1/09-net`), toolkit `mdfile-dirlist-compact` (task 5 based on #392), `mdfile-marquee` (item 19 based on main), and `mdfile-volumes` (#396 alert follow-up). Coordinate before editing any of them.

| PR | Branch | Base | Worktree | What |
|---|---|---|---|---|
| #10 | `m0-windows` | `main` | the main checkout | M0: spikes S1–S8, PLAN fold, S8 laptop series |
| #11 | `m1/01-workspace` | `m0-windows` | `.claude\worktrees\m1-01-workspace` | Task 1, the workspace. It also carries PLAN §6 item 19, the "Shared with Inbound" note and the narrowed COM rule |
| #12 | `m1/02-address` | `m1/01-workspace` | `.claude\worktrees\m1-02-address` | Task 2, address parsing |
| #13 | `m1/03-listing` | `m1/02-address` | `.claude\worktrees\m1-03-listing` | Task 3, the pane listing. It pins toolkit `32804bfc` (the #392 branch) |
| #14 | `m1/09-net` | `m1/03-listing` | `.claude\worktrees\m1-09-net` | Task 9, network folders. It pins toolkit `8c727905` (the #392 branch) |
| #15 | `m1/08-pathbar` | `m1/09-net` | `.claude\worktrees\m1-08-pathbar` | Task 8, editable address and worker completion. `355a362` pins toolkit `616ce566` (#392 including #395); Windows gate 99 passed, four review rounds, ready. Search fallback deferred to worker. |

- **The main checkout** is on `m0-windows`. Its two untracked files under `spikes/s8-lean/results/` are this PC's invalid cold run. Leave them uncommitted, as decided.
- **mdfile has no CI.** `pwsh -NoProfile -File test.ps1` runs fmt, clippy `--locked -D warnings` and the tests, and is the gate.
- **Retargeting:** after #10 merges, retarget #11 to `main`, and so on down the stack, as each one merges.
- **The `CLAUDE.md` status table** still describes M0. Update it on the branch you're working on once M1 work merges. See §3.

### Toolkit (`Kaan88/markdown-shared-rs`, checkout `C:\Users\kaank\Desktop\markdown-shared-rs`)

The worktrees are under `C:\Users\kaank\Desktop\markdown-editor-ai\mds-wt\`. Every one of these has passed an independent review with a verdict of ready.

| PR | Branch | Worktree | mdfile task | Shared with Inbound |
|---|---|---|---|---|
| #391 merged `9bf2a01d` | `feat/host-winit-drop-off` | removed, pruned | 1b, the drop-target switch | — |
| #392 merged `9e0e0f52` | `feat/dirlist-stream-batches` | removed, pruned | 4, streamed listing plus `StreamHooks`; 9 applicable checks passed | Yes ("This PC") |
| #394 merged `5025d6f8` | `feat/chrome-pane-metrics` | removed, pruned | 1a, CS5 sizes from the caller; 9 applicable checks passed | Yes (bar height) |
| #395 | `feat/breadcrumb-pathbar` | `mdfile-pathbar` | 8, L6 path bar | Yes (C3 `PathBar`) |
| #396 merged `75cf508e` | `feat/volumes` | removed, pruned | 10, F4 volumes; 9 applicable checks passed, zero open PR alerts | Yes ("This PC", free space) |
| #400 merged `cd17c64e` | `feat/dirlist-compact` | removed, pruned | 5, compact worker listings; all nine applicable checks passed including CodeQL | Yes |
| #399 merged `cc35fe68` | `feat/select-marquee` | removed, pruned | 6 prerequisite, marquee and resizing; independent review ready after 3 rounds. Windows 99 passed, 5 ignored, 9 applicable CI checks passed. See `docs/features/l22-marquee.md`. | Yes (`with_deferred_resize(true)`; mdfile uses `false`) |
| #398 merged `77610a8a` | `feat/file-manager-glyphs` | removed, pruned | 12, six drawn glyphs; 55 passed / 5 ignored, 9 applicable checks passed; sheets in `%LOCALAPPDATA%\Temp\opencode\mdfile-glyphs-84f71faa` | — |

- **Update 2026-12-15:**
  - **#395 is merged** (merge commit `53d40202`). Removed its clean, merged `mdfile-pathbar` worktree and pruned.
  - **Toolkit `main` moved:** #397 (`33c0a439`) takes the macOS jobs off pull requests.
  - **#391 merged `9bf2a01d`** after 9 applicable checks passed, 2 macOS jobs excluded by #397. Removed the clean merged worktree and pruned. #392 refreshed against #391 and #399 at `f014beeb`, independently reviewed, 33 tests passed, CI restarted. #400 synced to `f014beeb`. #394 `42175507` (26 passed, 2 ignored), #396 `e2e5c931` (51 passed), #398 `84f71faa` (55 passed, 5 ignored) reviewed and pushed against `cc35fe68`. Pairwise merge-tree clean among #394, #396, #398 and #400. Recheck CI on these new heads before merging.
  - **#396:** CodeQL alert 26 (`rust/access-invalid-pointer`, high) flagged `*ppidl` in `crates/mdshared-app/src/volumes/windows.rs:631`. Pushed `30c4f943` uses typed PIDL handling and exactly-once unlock; combined and free-space notifications request a general refresh. Independent review ready after two rounds, Windows gate confirmed 51 volume tests passed. Confirm fresh CodeQL result before merging.
- **CI fix on 2026-12-14:** #391, #392, #394 and #395 had all failed the `changes-entry` check. Their `docs/CHANGES.md` entries lacked the `` `<merge>` `` prefix. That's fixed and pushed, and CI was re-running.
- **macOS CI:** the `macos (aarch64)` job is slow. It has been cancelled at its 90-minute limit before; that's a runner timeout, not a test failure.
- **Pending toolkit merges:** the owner granted merge discretion on 2026-12-15. #395 is done. Keep the independent reviews and wait for all applicable checks, including the final CodeQL result. The two macOS jobs are skipped by design on PRs.
  - First check whether any are already merged: `gh pr view <n> --repo Kaan88/markdown-shared-rs`.
  - All of them add an entry at the same spot at the top of `docs/CHANGES.md` (under `## Changes` → `### 2026-12-14`). After the first merge, the others will conflict there:
    1. Merge `origin/main` into the branch, keeping both entries, newest first.
    2. Push.
    3. Wait for CI to go green again before merging.

### Blocked, and what unblocks it

- **Task 6, Details:** #17 `0fd0f4e` from #16 pins toolkit `cd17c64e688f657828323b0e5916266d1f011577` with `winit_drop_target(false)` and marquee. Both reviewers cleared, 143 Windows tests passed; six masked comparisons in `m1-06-details/target/details-review/cd17c64e/`. See branch CLAUDE.md for exclusions. Type sorting disabled until extension labels can be sorted off-thread.
- **Task 12:** #18 `cee347b` from #17. Icon and worker activation reviews cleared, 152 tests plus one self-skipped network case. No file launch wiring yet. Join only after navigation approval; require validated explicit intent, a dedicated wake and fake-dispatch tests.
- **Navigation:** #19 `6f201d6` from #17 cleared both reviewers, 171 tests plus one self-skipped live network probe. Folder-only release preview in `target/preview-6f201d6/mdfile.exe`: static FatLTO/s, 4,813,312 bytes, startup smoke passed. SHA256 `B260A71BF2E96E67EAAE9F5B64042D0B261E3E2031778C9EE72FBA34021D8F48`.
- **In parallel:** `m1/11-sidebar` from #16 at `3dede69` passed 160 tests with the SMB test ignored. `m1/11-join` combines that branch with #19 using `docs/M1-SIDEBAR.md`. `m1/12-activation` combines #18 and #19. `m1/13-session` is syncing with #19; `m1/14-measure` forked from `8081670` and needs the final navigation fixes before integration. Verify each join before push.
- **Isolation:** set `MDFILE_SKIP_NET_TESTS=1` and `MDFILE_NO_STATE=1`, with disposable app data. Before the sidebar changes the real SMB probe runs by default and a self-skip is counted as a pass. On the sidebar branch it is explicitly ignored.
- **Preliminary size study:** navigation `ccff4fd`, Rust 1.100.0 Windows x64 MSVC, default features and unwinding. Release ThinLTO/3: 6,728,704 bytes (over 6 MB); FatLTO/3: 6,270,976; FatLTO/2: 5,922,304; FatLTO/s: 4,638,720; ThinLTO/s: 4,931,584. Per-command `CARGO_PROFILE_RELEASE_LTO` and `CARGO_PROFILE_RELEASE_OPT_LEVEL` only. Retest the integrated binary and compare timing before choosing a shipping profile. Check VC runtime imports and clean-machine launch separately.
- **Static runtime experiment on `ccff4fd`:** FatLTO/s plus `CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS='-C target-feature=+crt-static'` and `--target x86_64-pc-windows-msvc`: 4,771,328 bytes. `llvm-readobj --coff-imports` showed no VCRUNTIME import; isolated first-frame smoke exited 0 on the development PC. Clean Windows still untested. Detached size-study worktree removed and pruned.
- **Task 5:** mdfile #16 `0607cef` (`m1/05-compact` based on #15) pins toolkit #400. Two independent reviews cleared, Windows gate 114 passed. See branch CLAUDE.md for the Details remap contract and task 10 reconnect hook. Check #400's base and checks again once #392 merges.
- **Task 8** is in #15. Task 10's mdfile use comes with task 11, the sidebar.
- **Task 14 (measurements)** needs the real window. It uses this PC's `%LOCALAPPDATA%\mdfile-spikes\s8-data`. Keep that folder.
- **Preview build:** the owner wants a preview exe **only once basic file managing works**, meaning tasks 6 and 7 at least. Don't offer one before that.

### Toolkit items shared with Inbound (PLAN §6 "Shared with Inbound")

- **Implemented:** streamed listing (#392), path bar (#395), volumes (#396), and marquee selection with double-click column reset and `Shift+Left/Right` resize (#399). See merge state above.
- **Not started:**
  - L8 drag out (items 15 and 18), starting from S3's findings;
  - F5 icons by extension, which must work in-process off the UI thread and from mdfile's helper process;
  - W1b, several windows.
- **Which Inbound plan counts:** only Neon's Alternative B (`Kaan88/inbound`, `docs/plans/mdshared-port-antigravity/`). Ignore the other Inbound plans.

---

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
