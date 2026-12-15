# mdfile

A file manager to replace Windows Explorer as the everyday folder browser: powerful yet lean
and not intimidating. Built on [markdown-shared-rs](https://github.com/Kaan88/markdown-shared-rs),
the same family as mdview and mdedit.

**M1 folder-browsing preview (Windows).** From this worktree, run:

```powershell
cargo run --locked -p mdfile -- "$PWD\docs"
```

Omit the folder to restore the last committed folder, or start in the user directory on first use.
Double-click a folder or press Enter.
Use Alt+Left/Right/Up, Backspace, mouse buttons 4/5, or the buttons beside the address.
Right-click or hold Back for history. Ctrl+L edits the address, F5 refreshes, and Esc
cancels a load. A typed file path selects the file in its folder. Double-click a local
file or press Enter with just that file selected and focused to open it with its
Windows default action. M1 skips remote files, reparse points and offline placeholders.
Ctrl+B toggles Pinned and Drives. F6 moves between the address, sidebar and file list;
Tab also visits the column headers. Hold Shift to go backwards.

**M2 Grid preview.** With the file list focused, Ctrl+Shift+1 selects Details and
Ctrl+Shift+2 selects Grid. In Grid, Ctrl+wheel over the pane cycles through four
icon sizes, remembered separately for each live tab. F1 and F2 are preview-only
aliases for Details and Grid; they are reserved for the command palette and
Rename respectively. Grid uses drawn icons while thumbnail loading is disabled.

- [CLAUDE.md](CLAUDE.md): status, next step and working rules for agents
- [docs/BRIEF.md](docs/BRIEF.md): the owner's decisions
- [docs/PLAN.md](docs/PLAN.md): the plan the build starts from (spikes, milestones, architecture)
- [docs/research/](docs/research/): two independent research reports and their comparison
- [docs/mockups/index.html](docs/mockups/index.html): the mockup gallery (open locally in a browser)
