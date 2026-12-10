# Task: compare the research, make the mockups, write the final plan for mdfile

Working folder: C:\Users\kaank\Desktop\mdfile

Read, in order:
1. docs/BRIEF.md: the owner's settled decisions. They win over anything a researcher proposes.
2. docs/research/fable.md and docs/research/astra.md: two independent research reports on the
   same task (docs/research/PROMPT.md).
3. Whatever you need to check claims in ref/markdown-shared-rs (the toolkit), ref/sprawl and
   ref/markdown-viewer-rs. They are read-only references: change nothing there and build nothing
   inside them.

## 1. Compare: docs/research/COMPARISON.md

- Where the two reports agree (brief).
- Every real disagreement: what each says, which you choose, and why. Check disputed facts
  against the toolkit code or the web rather than picking the more confident voice.
- What each one missed that the other caught.
- Claims that are still unverified, and how to verify each (the spikes).

## 2. Mockups: docs/mockups/

Static HTML/CSS, no build step and no external network resources (no CDNs or web fonts:
use system fonts such as Segoe UI Variable / Segoe UI, Cascadia, or whatever the toolkit's apps
really use. Read how mdview and the toolkit draw: palettes, fonts, sizes, chrome, so the
"family" look is faithful and not invented). Draw icons inline as SVG.

- `docs/mockups/index.html`: a gallery linking every mockup, with one line each on what it shows
  and what decision it informs.
- The owner asked to **see both looks side by side**: (A) the mdview/mdedit family and (B) a
  Windows 11 / Fluent-like look, and **both icon approaches**: system-style shell icons against
  an own drawn icon set. A toggle on a page (look A/B, icons system/drawn, light/dark) is welcome
  as long as each combination looks right.
- Cover at least these screens and states, at a real window size (about 1280×800, at 1:1):
  first run (familiar, a cleaner Explorer); the details list with sidebar (places, drives and
  tree, collapsible); the icon/thumbnail grid; the compact list; tree-in-the-list; tabs; split
  on demand (before and after); the address bar while typing (autocomplete, `shell:`);
  instant search with results and the query filters; the command palette; the native context
  menu as it would appear; the file-op queue with progress, pause and cancel; the smart-conflict
  dialog; undo (toast or history); an offline network share that doesn't hang; settings (small,
  with advanced folded away). Progressive disclosure must be visible: show what is hidden at
  first and how it appears.
- Use realistic file names, sizes and dates (a developer's and an everyday user's folders), and
  no lorem ipsum.
- Check your pages in a browser if you can (screenshots through a headless Edge or Chrome are
  fine), and fix what looks wrong.

## 3. The plan: docs/PLAN.md

The single document the build starts from:
- Goals, non-goals and the lean targets with how they will be measured.
- The v1 feature list and the later list, each tied to the brief.
- UX spec: layout, navigation, keys, palette commands, mouse and drag behaviour, file ops,
  search UX and query language, errors and offline handling, first run, settings.
- The visual recommendation (you recommend one look and one icon approach, and the owner decides
  after seeing the mockups: say what would change your mind).
- Architecture: the repo layout of Kaan88/mdfile, its crates and modules, threads and processes,
  and the search index service (state the decision and what moves out of Sprawl).
- The toolkit work: each item new or from the roadmap (F1–F7, W1, ...), and whether it goes in
  markdown-shared-rs or in mdfile, in order.
- Windows integration: default folder handler registration and safe un-registration,
  "show in folder", the context menu, OLE drag and drop, Quick access sync, and network shares.
- Risks, ranked, each with its mitigation and the spike that retires it.
- Milestones from the spikes to an Explorer replacement, each with what it proves and how it is
  tested; and the first milestone broken into concrete tasks small enough to hand to an agent.
- **Questions for the owner**, ranked, each with your recommended answer.

## Rules

- Write only inside docs/ (COMPARISON.md, PLAN.md, mockups/**). Change neither research report
  nor BRIEF.md. Temporary files go in your own temp folder.
- Don't push, create repos, post or comment anywhere. Reading the web is fine.
- Plain, specific English. Mark what you checked as checked, and what you assumed as assumed.
- When done, reply in at most 20 lines: the main disagreements and how you settled them, the list
  of mockup files, the visual recommendation, and the top questions for the owner.
