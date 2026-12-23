# mdfile

A file manager to replace Windows Explorer as the everyday folder browser: powerful yet lean
and not intimidating. Built on [markdown-shared-rs](https://github.com/Kaan88/markdown-shared-rs),
the same family as mdview and mdedit.

**M2 folder-browsing preview (Windows).** From this worktree, run:

```powershell
cargo run --locked -p mdfile -- "$PWD\docs"
```

With settings enabled, mdfile restores the saved tabs and opens a supplied
folder in a new foreground tab. Without a folder, a new profile starts on Home.
Only the foreground folder loads at startup.

Ctrl+T opens Home, Ctrl+W closes the current tab, and Ctrl+Shift+T reopens
the last closed tab. Ctrl+Tab and Ctrl+Shift+Tab switch tabs. Drag a tab to
reorder it, middle-click to close it, or right-click for more commands.

Double-click a folder or press Enter.
Use Alt+Left/Right/Up, Backspace, mouse buttons 4/5, or the buttons beside the address.
Right-click or hold Back for history. Ctrl+L edits the address, F5 refreshes, and Esc
cancels a load. A typed file path selects the file in its folder. Double-click a local
file or press Enter with just that file selected and focused to open it with its
Windows default action. File opening skips remote files, reparse points and offline placeholders.
Ctrl+B toggles Pinned and Drives. F6 moves between the address, sidebar and file list;
Tab also visits the column headers. Hold Shift to go backwards.

**M2 Tree and Grid preview.** The status bar has Details, Grid and Tree buttons.
With the file list focused, Ctrl+Shift+1 selects Details, Ctrl+Shift+2 Grid and
Ctrl+Shift+3 Tree. In Tree, click a chevron or press Right to open a folder in
place and Left to close it. Open folders are remembered until the window closes.
Links and online-only folders do not open in place. In Grid, Ctrl+wheel over the
pane cycles through four icon sizes, remembered separately for each live tab. F2 is a
preview-only alias for Grid; it is reserved for Rename. Grid shows thumbnails for PNG
and JPEG files of up to 4 MB and 4 megapixels in local NTFS folders, and drawn icons for
everything else, including every file in a OneDrive folder or on a FAT or exFAT card.

**Command palette.** Ctrl+Shift+P, F1 or the ⋯ button lists what the window can do,
each with its key. Type part of a name or an ordinary word ("reload", "thumbnails").
A command that cannot run now stays in the list, dimmed, with the reason. Ctrl+H
shows or hides hidden items.

**Two panes and the clipboard.** Ctrl+Shift+S or the Split button puts a second folder
beside the first in the same tab. F6 changes sides, and Alt+Shift+Left or Right moves the
divider. Ctrl+C and Ctrl+X put the selected files on the Windows clipboard for other
programs, and Ctrl+Shift+C copies their paths. Paste is not built yet.

- [CLAUDE.md](CLAUDE.md): status, next step and working rules for agents
- [docs/BRIEF.md](docs/BRIEF.md): the owner's decisions
- [docs/PLAN.md](docs/PLAN.md): the plan the build starts from (spikes, milestones, architecture)
- [docs/research/](docs/research/): two independent research reports and their comparison
- [docs/mockups/index.html](docs/mockups/index.html): the mockup gallery (open locally in a browser)
