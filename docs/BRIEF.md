# mdfile — brief (owner's decisions, 2026-12-10)

A file manager to replace Windows Explorer as the everyday folder browser. **Powerful yet lean and
not intimidating.** The owner likes Double Commander and the other commanders but doesn't enjoy
using them: their **dense, dated look**, **two panes always**, and the **keyboard-first learning
curve** put them off. The goal is the power of a commander behind the face of a cleaner Explorer.

Built on the owner's toolkit **markdown-shared-rs** (Rust, hand-drawn UI on winit + softbuffer,
no web view, no UI framework). It is the same family as mdview (markdown-viewer-rs) and mdedit.

## References (local shallow clones, read-only: never edit them)

- `ref/markdown-shared-rs` — the toolkit. Start with README.md, docs/PORTING.md, docs/CATALOGUE.md,
  docs/ROADMAP.md (rows F1–F7 are the file manager's pieces), AGENTS.md, and the example
  `crates/mdshared-ui/examples/app_skeleton.rs`. F1 dirlist, F2 dirwatch and F6 image/thumbs are
  done. F3 file operations with undo, F4 volumes and F5 shell icons are open. F7, the shell
  context menu, was deferred but is now **wanted** (see below).
- `ref/sprawl` — the owner's disk analyser (Rust + WinUI 3, partly ported to mdshared). Its
  `crates/sprawl-core/src/mft.rs` reads the NTFS MFT for whole-drive scans in seconds **as
  administrator**, and it has a search query language (`ext:iso size:>1gb dm:lastmonth`).
  `docs/mockups/` shows the owner's mockup style.
- `ref/markdown-viewer-rs` — mdview, the reference for an app on the toolkit: its look, size and
  launch time.

## Decisions

| Topic | Decision |
|---|---|
| Name / repo | **mdfile**, a new repo Kaan88/mdfile pinning a commit of markdown-shared-rs. Local folder `C:\Users\kaank\Desktop\mdfile` |
| Platform | Windows first. Keep the code portable so Linux can follow (the toolkit has a `feat/linux` branch) |
| Role | **Default folder handler**: Win+E, "open folder" from other apps and "show in folder" open mdfile. Explorer stays the desktop and taskbar shell |
| Layout | **One pane by default, split on demand**: one key or button opens a second pane for copy/move, and it closes again |
| v1 must-haves | **Tabs** (restored on restart), **instant search** |
| Search | **Whole-drive index**, Everything-speed. Sprawl already reads the MFT, so reuse that work. **Open question for the researchers**: how to get the index without the file manager running elevated (a shared crate plus an elevated service with a named pipe and USN journal? one-time elevation? query Sprawl? other?). Recommend one |
| Right-click | The shell's context menu entries (IContextMenu, with third-party entries) **merged into a menu drawn by mdfile** (mockup 13's alternative; owner, 2026-12-10). The raw native popup remains only as a fallback |
| Locations | Local drives and **network shares** (SMB/UNC, mapped drives) that never hang the UI when offline. Not needed: MTP phones, cloud placeholders, WSL (they must not break, but get no special work) |
| Views | **Details**, **icon/thumbnail grid**, and **tree** (a folder expands inline) as its own mode, separate from Details. **No compact list**: the owner dislikes it (2026-12-10) |
| Sidebar | **Places (pins, drives, recent) and a folder tree, both collapsible** |
| Input | **Mouse-friendly, keys optional**. Explorer's keys work, plus a **command palette** for power without memorising |
| File ops | **Undo for everything** (copy, move, rename, delete to the bin); a **queue** you can pause, reorder and cancel; **smart conflicts** (both files side by side, answer once for all); optional **verify** by hash |
| Preview | **Not in v1.** Later a toggleable pane, with Markdown handed to mdview |
| Icons | **Drawn icon set** (owner, 2026-12-10). System shell icons only as a theme option, if not too much work |
| Look | **mdview/mdedit family** (look A; owner, 2026-12-10, after the mockups: "gorgeous"). The Fluent look B only as a theme option, if not too much work |
| Lean targets | **Like mdview**: cold start under ~150 ms, about 30–50 MB RAM, one small exe, no runtime. Check the numbers against what mdview achieves |
| Keep from Explorer | **Quick access pins** (ideally kept in sync with Explorer's), **OLE drag and drop** with other apps, **address bar typing** (paste a path, `shell:` and `%env%`, autocomplete) |
| Not intimidating | **Progressive disclosure** (power features appear when relevant), and a **familiar first run** that looks like a cleaner Explorer, with no tour and no wizard |
| Later / not v1 | Archives as folders, built-in terminal (mdshared-term/pty exist), folder sizes, compare/sync, batch rename, preview pane. Design so they can be added; don't plan them in detail |

## Answers after the mockups (2026-12-10)

| Question (PLAN.md §10) | Answer |
|---|---|
| 1 Look and icons | Look A with drawn icons. Fluent and system icons as theme options only if cheap |
| Follow-up: visual fidelity (2026-12-15) | Follow the mockups almost down to the pixel. Compare actual renders against Look A with drawn icons at 1280×800, 1:1. |
| 2 Context menu | The merged menu, drawn by mdfile |
| 3 Search service | **Optional** and **least resources**: not installed by default, started on demand, exits when idle, nothing running between searches. The owner asked whether an elevated service makes Explorer ask for UAC: it doesn't (one prompt at install only) |
| 4 Win+E with a window open | A setting: new tab (default) or new window |
| Follow-up: Win+E and the taskbar Explorer button (2026-12-14) | Both follow the existing new tab / new window setting when mdfile has a window open |
| 5 Search box default | This folder, as recommended |
| 6 Compact list | Dropped. Tree and Details are separate modes |
| 7 Delete on a share with no bin | Allow, after a warning that it can't be undone |
| 8 Split key | `Ctrl+Shift+S` |
| Follow-up: look B / system icons | Look B after 1.0; system icons as an Appearance switch (off by default) in M5 |
| Follow-up: search service defaults | Keep the index file on disk; idle exit after 10 minutes |
| Follow-up: resident search service (2026-12-14) | Keep PLAN's Advanced switch "Keep the search service running", off by default; on-demand start and idle exit stay the default |
| Follow-up: Tree view | Owner unsure; the plan's recommendation stands provisionally (open folders remembered per folder), revisit in a build |
| Follow-up: new window before M6 | A second process with its own queue and undo is fine for pre-1.0 builds |
| Follow-up: COM before the first frame (2026-12-14) | No OLE or drop-target registration before the first frame. winit's own taskbar `CoInitializeEx`, which nothing outside winit can turn off, is accepted rather than patching winit |
| Follow-up: file operations (2026-12-20) | Proven outside code where it fits, without cutting features. Copy with Windows' `CopyFile2`, several files at once, new files straight to their real name (a temporary name only when replacing); the Recycle Bin through Windows' own engine. rustyfiles rejected (too new, AI-written). Search stays on Sprawl's code |
| Follow-up: file operation safety (2026-12-20) | After an independent review: a move to another drive may take longer than a copy, because the copy is flushed and checked before the original is deleted; after a crash, a half-copied file mdfile cannot prove is its own stays for the owner to see; replacing a file may use extra space for a backup until the replace is done; when Windows cannot reliably recycle an item, mdfile refuses and offers a separately confirmed permanent delete |
| Follow-up: outside code (2026-12-21) | Licences: CC0, BSL-1.0 and Unicode-3.0 are allowed besides MIT, Apache and BSD; no GPL or LGPL in the exe. Exe limit raised from 6 MB to 8 MB ("too conservative"). Unusual thumbnail formats may depend on the codecs installed on the PC, with a note when one is missing. Installer: Inno Setup |
| Remaining defaults | Accepted as recommended: index for enrolled accounts only; Home for the first window and Ctrl+T; no admin-only operations in v1; Windows 11 22H2+; no background instance |
| Spikes | S1 and S2 (registry) in a VM; S5 (index service) on the real PC; each removed afterwards |
| Repository | Kaan88/mdfile, **private** |

## Process

1. **Two independent researchers**, **Fable** (Claude) and **Astra** (GPT), each cover
   features, look, usability and implementation without seeing the other's work.
   Output: `docs/research/fable.md` and `docs/research/astra.md`.
2. **A third Fable** compares both, settles their disagreements, makes HTML mockups in
   `docs/mockups/`, and writes the final plan in `docs/PLAN.md`.

All outputs stay local files. Nothing is pushed, published or posted.
