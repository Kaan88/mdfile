# mdfile: working notes for agents

A file manager to replace Windows Explorer, built on markdown-shared-rs. **Status (2026-12-11):
planning finished, no code yet. Next: milestone M0, the eight spikes.**

## Read first

1. `docs/BRIEF.md`: the owner's decisions. They win over everything else, the plan included.
2. `docs/PLAN.md`: the plan the build starts from. §9 holds the milestones and the spikes S1–S8,
   and §10 the owner's answers (none are open).
3. As needed: `docs/research/COMPARISON.md` (why each disputed choice went the way it did), the
   two research reports, and the mockups (`docs/mockups/index.html`, opened locally in a browser).

## Where things stand

- **Done:** the brief, two independent research reports (Fable, Astra), the comparison, 19
  mockup pages, and the plan with every owner question answered.
- **Next, M0 spikes:** throwaway code in `spikes/<sN-name>/`, and a one-page result per spike in
  `docs/spikes/` (what was run and what was not). Where each may run (owner, 2026-12-10):

  | Spikes | Where | Status |
  |---|---|---|
  | S3 OLE drag and drop, S4 merged context menu, S6 several windows, S8 lean baseline | The owner's PC; harmless (code and measurements; S4 reads menus only) | Not started. The owner was asked "start these four now?" and **has not answered yet** |
  | S7 Recycle Bin and Quick access pins | The owner's PC; puts test files in the bin and pins a test folder | Needs the owner's go-ahead |
  | S5 index service | The owner's PC; installs a throwaway service (one UAC prompt, which the owner must approve), removed afterwards | Needs the owner's go-ahead |
  | S1 handler registry keys, S2 "show in folder" | **A Windows 11 VM only** | Needs a VM; the owner was asked whether one exists |

- **Done on Linux (2026-12-12):** S8's headless half, S5's
  portable half, S6 by reading the host, and S3 reading notes. Results and the findings that bear
  on PLAN.md are in `docs/spikes/README.md`; the Windows parts of each are still to run.
- Any spike that fails changes PLAN.md before code depends on it.

## Rules

- `ref/` holds read-only shallow clones for reference. It is gitignored, so recreate it if it's
  missing: `gh repo clone Kaan88/<name> ref/<name> -- --depth 1` for `markdown-shared-rs`,
  `sprawl` and `markdown-viewer-rs`. Never edit, build or run cargo inside `ref/`.
- The toolkit was read at commit `745a073`. Pin mdfile to a commit, and read the toolkit's
  `docs/CHANGES.md` when moving the pin.
- Cargo: use the defaults. Never set a custom target or build directory (the user's global
  CLAUDE.md explains why).
- How work was run so far: the owner's workers (`cc-fable` for research and design,
  `gpt-6.2-astra` as the independent second opinion), coordinated from the main session.
  Astra has the owner's GitHub sign-in: always tell it not to push or post.
- Outputs stay local or in this private repo. Publish nothing elsewhere without asking.
- Commit only when asked; branch off `main` for code work.
