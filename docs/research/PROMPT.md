# Research task: mdfile, a file manager to replace Windows Explorer

Working folder: C:\Users\kaank\Desktop\mdfile

Read C:\Users\kaank\Desktop\mdfile\docs\BRIEF.md first. It holds the owner's decisions, and they
are settled: design within them. Where the brief leaves something open, or a decision has a cost
the owner may not see, say so plainly and recommend.

You are one of two independent researchers. The other one answers the same task separately, and
a third agent then compares the two reports. So think for yourself and don't hedge toward a
middle. Concrete, opinionated recommendations with reasons are worth more than surveys.

## What to cover

1. **Prior art.** What to take and what to avoid from Explorer (Windows 11), Double Commander /
   Total Commander, Directory Opus, OneCommander, Files (files-community), XYplorer, macOS Finder,
   Nautilus/Dolphin, Everything (voidtools) and anything else relevant. Concentrate on why
   commanders feel intimidating and how to keep their power without that.
2. **Features for v1 and after.** A v1 list grounded in the brief, and a later list in rough
   order. For each feature, how it stays out of the way until wanted (progressive disclosure).
3. **Usability.** The first run; navigation (address bar, breadcrumbs, back/forward/up, tabs,
   split on demand, sidebar); selection; type-to-jump; the command palette and its commands;
   keys (Explorer's set plus what you add); mouse and drag-and-drop behaviour (including OLE with
   other apps and between the panes); how the copy/move/delete queue, conflicts and undo look and
   feel; search UX and its query language (you can reuse Sprawl's); errors, and slow or offline
   network shares.
4. **Look.** Both directions the owner wants to see: (a) the mdview/mdedit family (read how the
   toolkit draws chrome, palettes and fonts), and (b) a Windows 11 / Fluent-like look. For each:
   layout, density, typography, colour, icon approach (system shell icons against an own drawn
   set), light and dark. Describe each screen precisely enough that a mockup maker can draw it
   from your words: regions, sizes in px, what sits where. List the screens and states the
   mockups must show.
5. **Implementation.** Map every feature to the toolkit: what exists (with module paths), what is
   on the roadmap (F1–F7, W1 host, ...), and what is new. Architecture: crates and modules of the
   mdfile app, threads/workers, the listing model for 100k+ entries, virtualised drawing, icon and
   thumbnail pipeline, the file-op engine (F3) with its undo log and fake-filesystem tests, and
   the Windows integration (default folder handler registration for Win+E / folder open /
   "show in folder" and how to undo it safely; IContextMenu; OLE drag and drop; Quick access
   sync; shell: paths; volumes and the drive arrival and removal events). Say which items belong
   in the toolkit (shared) and which in the app.
6. **The search index decision.** Sprawl reads the MFT as administrator
   (ref/sprawl/crates/sprawl-core/src/mft.rs). mdfile runs unelevated. Compare the options (an
   elevated service with a live USN-journal index and a named pipe, shared by Sprawl and mdfile;
   one-time elevation; querying Sprawl; a non-elevated walk with a persistent cache; anything
   better), covering security, install, memory, freshness, network drives and non-NTFS volumes.
   **Recommend one**, and say what moves out of Sprawl into a shared crate.
7. **Lean targets.** Check them against the real state: measure or read what mdview achieves, if
   you can build or run it without much cost. Name what threatens them (COM/shell icon calls,
   IContextMenu, the search index) and how to keep it off the startup path.
8. **Risks and open questions** for the owner, ranked.
9. **A phased roadmap**: milestones from a first browsing window to an Explorer replacement, each
   with what it proves.

## Rules

- **Write exactly one file: C:\Users\kaank\Desktop\mdfile\docs\research\<YOUR FILE>.md** (named
  below). Create or change no other file anywhere. The folders under ref\ are read-only
  references: don't build inside them in a way that writes files there (no `cargo build` inside
  ref\). If you want to build something, say so in the report instead.
- Don't push, open PRs or issues, comment or post anywhere. Reading the web and GitHub is fine.
- Cite toolkit code as path:line where it matters. Mark what you checked as checked, and what
  you assumed as assumed.
- Plain, specific English. Use tables where they help. Length: as long as it needs and no
  longer; aim for a report a careful reader can finish in about 30–40 minutes.
- When done, reply with a summary of no more than 15 lines: your top recommendations, the search
  index choice, and your biggest risk.
