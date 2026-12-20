# mdfile — whole-app code reuse review

**20 December 2026 · mdfile `8f2a297` · markdown-shared-rs `c8e3eae` · Sprawl `ca0a33f`**

## 1. Executive summary

**My recommendation is to add very few new dependencies.** The existing toolkit, Sprawl, Microsoft's Windows APIs and the M0 experiments already cover much more of the remaining work than the plan suggests. The greatest opportunity outside those projects is to borrow specific, tested techniques from established applications.

There are three findings that deserve immediate attention.

- **The licence rule already conflicts with existing dependencies.** `notify` uses CC0, its `xxhash-rust` dependency uses the Boost licence, and the toolkit uses a Unicode-licensed data dependency. None is GPL, but all fall outside the stated list. [S]
- **The executable has only about 320 KB left.** The shell helper is another mode of the same executable. Putting code there protects startup and responsiveness, but saves no executable space. Full regular-expression support alone could exceed the remaining allowance. [S, I]
- **The existing PNG decoder has a reported crash on malformed pictures.** The toolkit already catches decoder panics, which helps. A fix exists upstream but was still awaiting a published release when checked. [S, D]

### The ten most valuable reuse picks

Ranked by the work and risk I believe they save. The ranking is my judgment. [I]

| Rank | Reuse | What it saves |
|---:|---|---|
| **1** | **Files' shell menu implementation**, combined with mdfile S4 | The difficult parts of reading third-party menus, loading submenus, invoking commands and surviving stalled extensions. |
| **2** | **Sprawl's query engine and MFT reader**, combined with S5 | Another search language, another disk reader and much of the Windows service groundwork. |
| **3** | **Microsoft's DragDropVisuals sample**, combined with S3 | Implementing every clipboard and drag-and-drop COM detail ourselves. Especially valuable for reporting successful moves safely. |
| **4** | **Windows' thumbnail and icon services** | Shipping large image decoders, video libraries and executable icon parsers. Also gives results familiar to Explorer users. |
| **5** | **The toolkit's existing palette, fuzzy matcher, commands and tree models** | Four proposed dependencies or custom implementations. These components already exist. |
| **6** | **Files' Quick access implementation** | A promising answer to the unresolved problem of identifying genuine pins on non-English Windows. It reads `System.Home.IsPinned`. |
| **7** | **The toolkit's settings, handover, updater and crash modules** | Much of M6's application infrastructure, with no additional framework. |
| **8** | **`memmap2` 0.9.12**, in `mdindex.exe` | A mature, small wrapper around Windows memory mapping. Particularly useful for the saved-index startup target. |
| **9** | **Windows' SHA-256 implementation** | Copy verification without adding a hashing library or changing the planned algorithm. |
| **10** | **`windows-service` 0.8.1**, selectively in `mdindex.exe` | Service startup, shutdown and status bookkeeping. Keep S5's security and installation decisions. |

**What I would approve for engineering trials:** `memmap2`, `windows-service` and `regex`. I would keep `walkdir` available for comparison. Everything else should first use the code already present or the Windows API.

### Evidence and estimates

Throughout this report:

- **[S]** Verified in source, including manifests and repository history.
- **[D]** Verified in documentation, release records or a reported issue. An issue report establishes that someone reported a problem, not that mdfile reproduces it.
- **[M]** Measured by the mdfile spike researchers or the owner.
- **[I]** My recommendation, interpretation or estimate.

All size figures below are **[I]**, in additional stripped Windows executable KB, with fat LTO where applicable. They are deliberately ranges. I performed no builds. Dependency figures count direct, relevant Windows dependencies unless otherwise stated. Existing dependencies may add little or no new code.

The current **5.68 MB** figure is the owner's measurement. **[M]** The remaining 0.32 MB is arithmetic using the same units.

---

## 2. Milestone recommendations

The following abbreviations keep the tables readable.

| Source | Provenance and maintenance |
|---|---|
| **T** | Owner's toolkit at `c8e3eae`. Existing project code. Its individual components have varying maturity. |
| **A** | mdfile at `8f2a297`, including its M0 experiments. Existing project code. |
| **S** | Owner's Sprawl at `ca0a33f8a9`. Existing project code. |
| **W** | Microsoft `windows` 0.62.2, MIT or Apache-2.0. Repository since 2019, 84 contributor accounts, zero AI markers in the most recent 100 commits inspected. Already linked. |
| **F** | Files at `df29d75dc9`, MIT. Repository since 2019, 317 contributor accounts, zero AI markers in the last 100 commits inspected. Latest release inspected was v4.4. |
| **MS** | Windows-classic-samples at `434f6002bd`, MIT. Repository since 2015, 15 contributor accounts. One Copilot marker among 56 commits. The relevant drag sample was imported in 2016. |

These are source and GitHub API observations. [S] The AI check is a screening method, not proof of human authorship. More detail follows in section 4.

### M2 — a pleasant browser

| Function | Recommended source | Licence and track record [S] | Added KB [I] | When | What mdfile still writes | Risk [I] |
|---|---|---|---:|---|---|---|
| Command palette and ranking | T `mdshared-ui/src/palette.rs:1–5,24`, `mdshared-app/src/fuzzy.rs:1–9` | Owner code, already pinned | 0–15 | On opening palette | Command catalogue, synonyms, recent use, disabled reasons | Low |
| Go to folder and Ctrl+P | T palette, existing address completion, S query ranking | Owner code | 5–15 | On demand | Scope selection, cancellation, recent locations | Low |
| Tree view | A `mdfile-core/src/treelist.rs:196–418` | Owner code, already implemented in part | 0–10 | After frame | Expansion persistence, navigation, error rows | Low–medium |
| Sidebar folder tree | T `mdshared-ui/src/outline.rs:1–8`, `dirlist/folder_read.rs:1–10` | Owner code | 5–20 | Expand on demand | Folder-only filtering, reveal active folder, remote-drive handling | Medium |
| JPEG and PNG thumbnails | T `mdshared-text/src/image.rs:1–25`, A grid workers | `png` 0.18.1 and `zune-jpeg` 0.5.15, see below | 0 | Existing workers | Decoder fixes and memory tests | Medium |
| WebP, HEIC, AVIF, RAW and video | W `IShellItemImageFactory`, Windows codecs, MS video sample | W, MS | 10–35 | Helper, visible rows only | Cache, cancellation, fallback graphics | Medium |
| Natural sort | Existing T comparison, W `StrCmpLogicalW` for compatibility tests | Owner code, W | 0–5 | Listing worker | Tie-breaks and Explorer comparison fixtures | Medium |
| Case-insensitive comparison | W `CompareStringOrdinal`, exact native paths for identity | W | 1–4 | As needed | Per-directory case sensitivity and lossless path handling | Medium |
| Key editor | T `keys.rs:75–146`, `commands.rs:1–15,129–168` | Owner code | 5–15 | Settings | Capture UI, reset, conflict display, missing keys | Low |
| Tabs, placement, Home, themes, status | A `state/tabs.rs`, T `window_state.rs`, existing UI widgets | Owner code | 0–20 | Cached state at startup | Complete interactions and lazy restoration | Low |

#### Palette and shortcuts

The proposed `nucleo-matcher` would duplicate an existing capability. The toolkit's matcher already scores word starts, consecutive characters, prefixes and highlighted positions. The palette already maintains ranking and selection. [S]

I would add a short synonym list to each command. For example, typing “trash” should find “Delete”, and “other pane” should find copy and move commands. Recent use should break otherwise similar scores. Exact command matches should win. [I]

There is a small genuine gap in shortcuts. `keys.rs:125` parses function keys through F24, while its Windows event conversion at `369–380` stops at F12. Insert and the remaining function-key events still need work. [S]

#### Thumbnails

| Format | First choice [I] | Reason |
|---|---|---|
| JPEG | Existing `zune-jpeg` | Already paid for and bounded by mdfile's grid worker. |
| PNG | Existing `png`, after addressing the reported panic | Already paid for. |
| WebP | Windows thumbnail service, then installed Windows codec | Avoid another decoder. |
| HEIC / AVIF | Windows thumbnail service and available codecs | Installed support varies. |
| Camera RAW | Windows thumbnail providers | Camera-specific support changes over time. |
| Video | Windows thumbnail provider, Media Foundation if necessary | Avoid bundling a video stack. |
| Unsupported or damaged file | Drawn type icon | Keep scrolling and navigation responsive. |

Microsoft documents that some [Windows imaging codecs](https://learn.microsoft.com/en-us/windows/win32/wic/native-wic-codecs) are installed separately. The [shell image factory](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-ishellitemimagefactory-getimage) explicitly warns against extracting images on the UI thread. [D]

The existing grid already limits its budget to 24,000,000 bytes, with 256 slots, 16 outstanding requests and input limits. It catches unsuccessful decoding. [S] `crates/mdfile/src/gridview/thumbnail.rs:21–32`, `thumbnail/workers.rs:134`.

**Important:** Windows cannot guarantee every requested format on every clean computer. Supporting every format independently of installed codecs would require an additional distribution decision. [I]

#### Explorer-compatible sorting

Microsoft's [StrCmpLogicalW documentation](https://learn.microsoft.com/en-us/windows/win32/api/shlwapi/nf-shlwapi-strcmplogicalw) confirms numerical, case-insensitive comparison and warns that its ordering can change between Windows releases. [D]

I would keep mdfile's optimized native Rust comparison for now. Compare its output against Explorer on a folder containing numbers, leading zeroes, punctuation, Turkish letters, accents, emoji and mixed scripts. Benchmark `StrCmpLogicalW` over precomputed UTF-16 names before considering it for all comparisons. [I]

Use [CompareStringOrdinal](https://learn.microsoft.com/en-us/windows/win32/api/stringapiset/nf-stringapiset-comparestringordinal) where Windows-style case-insensitive string comparison is wanted. Never use a display-sort comparison to determine whether two files are the same file. [D, I]

### M3 — file operations, clipboard and split

| Function | Recommended source | Licence and track record [S] | Added KB [I] | When | What mdfile still writes | Risk [I] |
|---|---|---|---:|---|---|---|
| Clipboard files | MS `DragDropVisuals/DataObject.cpp:55–136`, A `s3-ole/src/hdrop.rs:1–47` | MS, W, owner code | 8–25 | On copy, cut or paste | Format ownership, cut rendering, completion reporting | High |
| OLE drag both ways | MS `DragDropVisuals.cpp`, A S3 `source.rs`, `effect.rs`, `drag.rs` | MS, W | 15–40 | Register after first frame | Hit testing, effects, drag image, modal redraw | High |
| SHA-256 verification | W BCrypt APIs, T `update.rs:629–741` as existing reference | W and owner code | 2–8 | Operation worker | Streaming, cancellation, checking the right file and streams | Medium |
| Rename and new file/folder | T `files.rs:276`, `files/no_replace.rs` | Owner code | 3–10 | On command | Durable operation records and recovery | High |
| Copy and cross-volume move | Existing `CopyFile2` decision and A copy-speed spike | W and owner code | 10–30 for bindings and basic control | Operation workers | Queue, recovery, verification, metadata, cancellation | High |
| Recycle Bin | Yazi `cc02615`, A S7 | MIT, 2023, 187 contributors, 0/100 markers | 15–40 | Helper | Exact undo tickets, volume policy, quota and recovery | High |
| Conflict sheet and previews | T `overlay::Sheet`, existing grid thumbnail workers, F5 | Owner code, W | 5–20 | On conflict | Side-by-side facts, apply-to-all rules, stale-file handling | Medium |
| Volumes and free space | T `volumes.rs:1–10`, `volumes/windows.rs:1–8` | Owner code, F4 done | 0–5 | Cached at frame, probes later | Queue admission, space changes, device removal | Medium |
| Long paths | W wide-character APIs, existing native path storage | W | 2–8 | At operation boundary | UNC and long-path conversion, shell limitations | High |
| Split, operations panel and toasts | T `splitter.rs:1–5`, existing sheets, rows and toasts | Owner code | 5–25 | On demand | Per-tab panes, queue UI, undo and redo | Medium |

The operation engine itself will add further code. These estimates do not price the complete journal, recovery state machine or every dialog. [I]

#### The most useful clipboard code

Microsoft's [DataObject.cpp](https://github.com/microsoft/Windows-classic-samples/blob/434f6002bdf9cf9829406c3ff2b33387982d6168/Samples/Win7Samples/winui/shell/appplatform/DragDropVisuals/DataObject.cpp#L97-L136) demonstrates delegating storage of additional clipboard formats to a shell-provided data object. That removes a substantial amount of delicate COM storage work. [S]

Use it with [SHCreateDataObject](https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shcreatedataobject) and the existing S3 format code. [I]

**A move completion detail matters for data safety.** Microsoft documents different completion messages for a move performed by the destination and one where Explorer remains responsible for deleting the original. Sending both `Performed DropEffect = MOVE` and `Paste Succeeded = MOVE` can instruct the source to delete its copy. [D]

When mdfile has already moved the files, follow the optimized-move protocol. Report success only after completion. Never send success for the whole selection after a partial move. Test both directions against Explorer. [I]

[Microsoft shell transfer scenarios](https://learn.microsoft.com/en-us/windows/win32/shell/datascenarios) · [Shell clipboard formats](https://learn.microsoft.com/en-us/windows/win32/shell/clipboard)

S3's `hdrop.rs:5–6` explicitly excludes filenames containing unpaired UTF-16 surrogates. Production code should use native Windows strings throughout. [S, I]

#### Verification

The plan explicitly calls for SHA-256 in `PLAN.md:154`. [S]

Windows already provides [BCryptCreateHash](https://learn.microsoft.com/en-us/windows/win32/api/bcrypt/nf-bcrypt-bcryptcreatehash), [BCryptHashData](https://learn.microsoft.com/en-us/windows/win32/api/bcrypt/nf-bcrypt-bcrypthashdata) and [BCryptFinishHash](https://learn.microsoft.com/en-us/windows/win32/api/bcrypt/nf-bcrypt-bcryptfinishhash). [D]

I would use those APIs. There is no additional Rust hashing dependency, and the algorithm stays consistent with the plan. Keep the toolkit's existing SHA-256 tests as comparison vectors. [I]

#### Recycle Bin

Yazi's implementation is a good starting point, with an important qualification. The application is more than three years old, but the inspected Windows trash directory dates from July 2026 and only two authors appeared in its 15 commits. [S]

[Shell item implementation](https://github.com/sxyazi/yazi/blob/cc02615c7cfba9371273e16b911bfa0776f55a16/yazi-fs/src/trash/windows/shell_item.rs#L104-L115) · [Operation implementation](https://github.com/sxyazi/yazi/blob/cc02615c7cfba9371273e16b911bfa0776f55a16/yazi-fs/src/trash/windows/trash.rs#L225-L245)

Keep the owner's decision. Treat this code as a reviewed starting point for calling Windows, with S7 and the independent safety review determining whether deletion is allowed. [I]

#### Long paths

Microsoft documents the [long-path requirements](https://learn.microsoft.com/en-us/windows/win32/fileio/maximum-file-path-limitation), including the application manifest and the system setting. [D]

Use lossless Windows paths and extended-length paths for the file operations that support them. Keep the user-facing path readable. Never change the machine-wide setting automatically. Test long local paths, extended UNC paths, trailing dots, spaces, junctions and nonstandard Unicode names. [I]

### M4 — search and indexing

| Function | Recommended source | Licence and track record [S] | Added KB [I] | When | What mdfile still writes | Risk [I] |
|---|---|---|---:|---|---|---|
| Folder walk without service | T `dirlist`, optionally `walkdir` 2.5.1 | MIT option, 2015, 37 contributors, 0/100 markers, 2 direct deps | 0–20 | Search workers | Bounded concurrency, cancellation and incomplete-result reporting | Medium |
| Glob and pattern selection | S `filter.rs:82–92`, `query.rs:171–184` | Owner code | 3–12 | Search or selection | Adapt search records and native names | Low |
| Regular expressions | `regex` 1.13.2 through Sprawl | MIT/Apache, 2014, 207 contributors, 1/100 marker, 2–4 direct deps | 250–850 | Compile queries on workers | Size limits, error display, cancellation, parity tests | High for size |
| Dates, sizes and query syntax | S `query.rs:504–558,725–787,882` | Owner code | 15–50 | Search | Windows local dates, invalid values, unsupported predicates | Low–medium |
| Service lifecycle | `windows-service` 0.8.1 alongside A S5 | MIT/Apache, 2018, 26 contributors, 0/100 markers, 3 direct deps | 0 main, 15–45 service | Optional service | Privileges, installation, idle exit and diagnostics | Medium |
| Named pipe | A S5 `pipe.rs:40–78`, W Windows pipe APIs | W, owner code | 5–20 main | On search | Protocol, version negotiation, deadlines, account checks | High |
| Mapped snapshot | `memmap2` 0.9.12 | MIT/Apache, 2020, 64 contributors, 0/100 markers, 0 required Windows deps | 0 main, 3–12 service | Service startup | File format, validation, ownership and recovery | Medium–high |
| MFT reading | S `mft.rs`, A S5 `mft.rs` | Owner code | 0 main | Service | Shared API, memory limits, hard-link handling | High |
| USN journal | A S5 `journal.rs:14–91,139–160` | Owner code, W | 0 main | Service | Replay, cursor recovery, volume swaps, quarantine | High |
| Results, scopes and share indexing | A existing listing, S query engine | Owner code | 10–35 | On search | Incremental results, freshness labels, Ctrl+P integration | Medium |

#### Folder walking

I would **choose `walkdir` over `ignore`**, provided it demonstrates an advantage over the existing directory reader. [I]

`ignore` 0.4.35 is established and maintained. It has eight relevant direct dependencies, including glob and regex machinery. Its standard filters are designed for source-code searches. A file manager must deliberately handle hidden files, ignored files, unreadable folders and links. [S]

[ignore's standard filters](https://github.com/BurntSushi/ripgrep/blob/3e85c6c148/crates/ignore/src/walk.rs#L888-L901)

`walkdir` 2.5.1 is already in `Cargo.lock:2788` through `notify`. Its default follows a root link, so review `follow_root_links(false)` explicitly. Its Windows implementation needs the same junction and placeholder tests as the existing walker. [S, I]

My first trial would use the toolkit's existing worker-based directory reader with an iterative queue. Its results already match the browsing model. Compare that against `walkdir` on the owner's SSD and an unavailable share. [I]

#### Regex is the main size problem

Sprawl already uses `regex::bytes::RegexBuilder` in `query.rs:42,1821`. It sets limits on the compiled expression and its working cache. [S]

The [regex documentation](https://docs.rs/regex/1.13.2/regex/) describes its performance and Unicode feature choices. The default configuration brings `regex-automata`, `regex-syntax`, `aho-corasick` and `memchr`. [D, S]

I recommend three comparison builds in the later implementation work.

1. The existing Sprawl configuration, as the compatibility baseline.
2. `regex` with automatic performance features reduced, while retaining the Unicode semantics used by Sprawl.
3. The same full query engine in the separately installed index service, measuring the service and main application separately.

The service-free version still needs regular expressions. Moving them into `--shell-host` would leave their code in `mdfile.exe`. Removing Unicode support simply to save bytes would change the search language. [I]

Do not declare the 6 MB requirement achieved until this has been measured.

#### Service and mapped index

`windows-service` 0.8.1 has ten stable releases in the registry history inspected, including the May 2026 release. It depends on `bitflags`, `widestring` and `windows-sys`. Its maintainers include several substantial Mullvad contributors. No matching open crash or data-loss title appeared in the targeted search. [S, D]

[Service dispatcher and callback implementation](https://github.com/mullvad/windows-service-rs/blob/82fe85adb2/src/lib.rs#L21-L45)

I would use it for Windows' service bookkeeping if it makes S5 shorter. Keep direct Windows calls for the restricted service identity, access rights and installation policy. [I]

`memmap2` is the strongest new crate candidate. Its Windows backend has no required Windows dependency in the selected configuration. Its safety documentation explains the danger of modifying files that remain mapped. [S] Local registry `memmap2-0.9.12/src/lib.rs:226–235`.

Use immutable snapshot generations. Validate offsets and lengths before exposing records. Publish a new generation only after it is complete. Keep the previous valid generation until readers have finished with it. [I]

**Measured by S5 on the owner's machine:** approximately 6.15 million names, 31.03 ms median warm response after restart, but 2.70 seconds to the first saved-index reply. The latter missed the two-second goal. [M] `docs/spikes/s5-index.md:440–456`, `PLAN.md:836–849`.

Mapping is a justified experiment. It is not yet evidence that the target will be met. [I]

#### Named pipes

S5 already creates a local-only pipe with an explicit list of permitted accounts and rejects remote clients. [S] `spikes/s5-service/src/pipe.rs:40–78`.

Microsoft documents the importance of specifying [named-pipe access rights](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights) and [service access rights](https://learn.microsoft.com/en-us/windows/win32/services/service-security-and-access-rights). [D]

`interprocess` would still leave most of this work to mdfile. Use S5 for the elevated service. For the same-user shell helper, S4 already demonstrates supervised child-process communication using standard Rust pipes. [I]

### M5 — the Windows shell

This is where I found the most valuable external application code.

| Function | Recommended source | Licence and track record [S] | Added KB [I] | When | What mdfile still writes | Risk [I] |
|---|---|---|---:|---|---|---|
| Shell context menu tree | F `ClassicContextMenuBackend.cs:34–69,112–160`, A S4 | F, W | 20–50 | Helper, first right-click | Translation to mdfile menu rows, stable IDs | High |
| Lazy and owner-drawn menu items | A S4, W `IContextMenu2/3` | W, owner code | 10–30 | Helper, submenu open | Message forwarding, pixel capture, native fallback | High |
| Shell supervision | F `ContextMenuSession.cs`, A S4 `session.rs` | F, owner code | 8–20 | First shell request | Timeouts, restart, command-window lifetime | High |
| Per-file icons | W `SHGetFileInfoW`, `IShellItemImageFactory`, F `IconCache.cs` | W, F | 10–25 | Helper | Bitmap conversion, cache and invalidation | Medium |
| Extension icons and themes | W `SHGFI_USEFILEATTRIBUTES`, F generic icon cache | W, F | 3–10 | Only when enabled | Size and DPI-aware atlas | Low–medium |
| Shell thumbnails | W image factory, MS thumbnail and video samples | W, MS | Shared with M2 | Helper | Provider fallback, orientation and cancellation | Medium |
| Properties and Open with | W shell verbs, `SHOpenWithDialog` | W | 2–8 | Helper | Selection, owner window, lifetime | Medium |
| Shortcut `.lnk` support | W `IShellLinkW`, `IPersistFile`, winsafe reference | W, MIT reference | 3–10 | Helper | Broken links, arguments, safe resolution | Medium |
| `shell:` and known folders | A `shell_address.rs:214–300`, W `SHGetKnownFolderPath`, `SHParseDisplayName` | W, owner code | 0–8 | Worker or helper | Supported locations and native handoff | Medium |
| Quick access pins | F `InitializationCache.cs:67–101`, `WindowsQuickAccessService.cs:41–103` | F | 5–15 | Cached first, helper later | Confirm actual pin state, locale tests and recovery | Medium–high |
| Drag integration | S3 plus MS sample | MS, W | Shared with M3 | After frame | Real-app compatibility and modal repaint | High |

#### The Files source worth reading first

All links below are to the inspected commit.

| File | What to borrow |
|---|---|
| [ClassicContextMenuBackend.cs](https://github.com/Files-community/Files/blob/df29d75dc9514b3d0d0c9542fa5529bee0bf88bf/src/Files.App.Server/Shell/ClassicContextMenuBackend.cs) | Binding a selection, creating the hidden menu, reading the items, invoking commands and filling submenus. |
| [ContextMenu.cs](https://github.com/Files-community/Files/blob/df29d75dc9514b3d0d0c9542fa5529bee0bf88bf/src/Files.App.Server/Shell/ContextMenu.cs) | Command lifetime and separation of classic and newer shell commands. |
| [ContextMenuSession.cs](https://github.com/Files-community/Files/blob/df29d75dc9514b3d0d0c9542fa5529bee0bf88bf/src/Files.App.Server/Shell/ContextMenuSession.cs) | Keeping a menu session alive while the application displays it. |
| [ContextMenuWorkerPool.cs](https://github.com/Files-community/Files/blob/df29d75dc9514b3d0d0c9542fa5529bee0bf88bf/src/Files.App.Server/Shell/ContextMenuWorkerPool.cs) | Separating shell work from the visible UI. |
| [IconCache.cs](https://github.com/Files-community/Files/blob/df29d75dc9514b3d0d0c9542fa5529bee0bf88bf/src/Files.App.Server/Caching/IconCache.cs#L12-L30) | Generic icon cache keyed by extension, folder status and requested size. |
| [FileThumbnailHelper.cs](https://github.com/Files-community/Files/blob/df29d75dc9514b3d0d0c9542fa5529bee0bf88bf/src/Files.App/Utils/Storage/Helpers/FileThumbnailHelper.cs) | Requesting icon and overlay data from another process. |
| [InitializationCache.cs](https://github.com/Files-community/Files/blob/df29d75dc9514b3d0d0c9542fa5529bee0bf88bf/src/Files.App.Server/Catalogs/InitializationCache.cs#L67-L106) | Finding actual pins using the Windows property system. |
| [WindowsQuickAccessService.cs](https://github.com/Files-community/Files/blob/df29d75dc9514b3d0d0c9542fa5529bee0bf88bf/src/Files.App/Services/Windows/WindowsQuickAccessService.cs) | Pinning, unpinning, cache invalidation and waiting for Windows to settle. |

These are design and code references, with an MIT licence. [S]

**Qualification:** Files is a mature application, but its current `ClassicContextMenuBackend.cs` appeared in November 2026. Its file history contained one commit. Its Quick access implementation has a longer history, with 14 commits from six authors since May 2024. [S]

I would translate selected techniques into the existing Rust S4 implementation. I would not transplant its entire server architecture. [I]

#### Context menu reliability

S4 is a useful warning about relying too heavily on a successful demonstration.

- The original fresh menu measurement was **282 ms** median. [M]
- The warm round trip was **37 ms**. [M]
- In the review rerun, **19 of 20 selections timed out**. A Google Drive extension was implicated in traced stalls. [M]
- One JPEG added approximately **66 MiB** in the helper. [M]

`docs/PLAN.md:1044–1053`, `docs/spikes/s4-menu.md:50–56`.

Keep mdfile's own commands available immediately. Supervise the shell process independently. If the shell helper owns an open Properties window, preserve that process and direct retries to a fresh helper. [I]

Microsoft's [IContextMenu3 documentation](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nn-shobjidl_core-icontextmenu3) confirms its role in owner-drawn menu items. Some items will still require the native popup fallback. [D, I]

#### Quick access pins — a useful new lead

Files enumerates the Home namespace and reads the Boolean shell property:

`System.Home.IsPinned`

The relevant code is at [InitializationCache.cs:67–101](https://github.com/Files-community/Files/blob/df29d75dc9514b3d0d0c9542fa5529bee0bf88bf/src/Files.App.Server/Catalogs/InitializationCache.cs#L67-L101). [S]

This could replace S7's dependence on the English wording of “Unpin from Quick access”. S7 found nine genuine pins among twelve folders on the tested machine. It also observed successful changes despite the invoking handler stalling. [M] `docs/spikes/s7-bin-pins.md:182–205`.

I would test the property on English and Turkish Windows installations, including frequent folders, redirected folders, UNC paths and unavailable drives. Treat a missing property as unknown. Never automatically unpin an item based on an uncertain classification. [I]

#### Icons and shortcuts

Microsoft documents [SHGetFileInfoW](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shgetfileinfow) and [IShellLinkW](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nn-shobjidl_core-ishelllinkw). [D]

Use generic extension lookups for ordinary types when the system-icon option is enabled. Request the actual item's icon for `.exe`, `.lnk` and `.ico`. Keep the drawn icon available during lookup. Cache by the file's identity, modification stamp, requested size and display scale. [I]

For shortcuts, the shell knows about target paths, arguments, working directories and icon locations. A separate binary parser adds maintenance without solving shell integration. [I]

For Properties, Open with and known folders, use [ShellExecuteExW](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shellexecuteexw), [SHOpenWithDialog](https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shopenwithdialog), [SHGetKnownFolderPath](https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shgetknownfolderpath) and [SHParseDisplayName](https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shparsedisplayname). [D]

### M6 — Explorer replacement and release

| Function | Recommended source | Licence and track record [S] | Added KB [I] | When | What mdfile still writes | Risk [I] |
|---|---|---|---:|---|---|---|
| Default-handler switch | W registry APIs, A S1, Files registry reference | W, F | 5–15 | Explicit Settings action | Journal, test, rollback, moved-exe recovery | High |
| Shell-window registration | A S2 and W COM interfaces | W, owner code | 15–40 | After frame | Window identities, selection, revocation | High |
| Single instance | T `single_mutex.rs:1–10`, UI `handover.rs:1–16` | Owner code | 3–12 | Early launcher path | Safe request validation, retries, window selection | Medium |
| Several windows | T W1b and A S6 | Owner code | 15–60 | Additional window requests | Shared queue and undo, independent window state | High |
| Installer | Windows Installer MSI through build-time tooling | Microsoft OS facility | 0 in app | Installation only | Stable paths, uninstall, optional service package | Medium |
| Updates | T `updater.rs:1–10`, `update.rs`, `selfupdate` | Owner code | 10–40 | After startup or manual | Signing validation, rollback and service coordination | High |
| Code signing | Windows SDK SignTool and W `WinVerifyTrust` | Microsoft tools and W | 2–8 | Shipping and update verification | Publisher verification, timestamping and key management | High |
| Crash reports | T `crash.rs:1–10` | Owner code | 3–12 | Minimal early hook | Redaction, local report viewer | Low |
| Minidumps | Windows Error Reporting, optional diagnostic mode | Windows facility | 0–5 | On crash | Consent, retention and support workflow | Medium |
| Logging | Existing `log` 0.4.35 plus small bounded writer | MIT/Apache, 2014, 131 contributors, 0/100 markers, 0 required deps | 3–15 | Buffer first, disk later | Rotation, privacy and operation IDs | Low |
| Settings and sessions | T `settings.rs:92–142`, A `session/store.rs:53–194` | Owner code | 0–8 | Small local read at startup | New fields and migration | Low |
| Accessibility | Existing `accesskit` 0.25.2 and `accesskit_winit` 0.34.2 | MIT/Apache and Apache, 2021 repo, 34 contributors, 0/100 markers | 0–20 | Existing adapter, expand on demand | Virtualized tree, focus, announcements | Medium |
| Localisation | Small internal message tables, Windows locale APIs | Owner code, W | 5–25 per language | Selected catalogue only | Translation, plural forms, locale tests | Medium |

#### Installer choice

| Option | Assessment [S, D, I] |
|---|---|
| **MSI using Windows Installer** | **Preferred.** Stable installation location, automatic uninstall records and a documented service installation mechanism. Keep the optional service separately installable. |
| MSIX | Attractive signing, uninstall and automatic-update facilities. Its packaging and registry rules make the exceptional Explorer-handler integration harder to establish. Require a prototype before choosing it. |
| WiX | Established installer authoring system. Current inspected release v7.0.1. Its source uses MS-RL, outside the whitelist. Use only as external build tooling if the owner permits that distinction. |
| Inno Setup | Mature and practical. Its own licence is outside the whitelist. Do not assume the licence is equivalent to MIT. |
| Velopack | Convenient deployment and update support, but introduces another installation model and a substantial Rust dependency graph. |
| `self_update` | Duplicates existing toolkit functionality and brings considerable networking, archive and parsing code. |

Microsoft references include [Windows Installer](https://learn.microsoft.com/en-us/windows/win32/msi/windows-installer-portal), [installer development tools](https://learn.microsoft.com/en-us/windows/win32/msi/windows-installer-development-tools), the [ServiceInstall table](https://learn.microsoft.com/en-us/windows/win32/msi/serviceinstall-table), [MSIX desktop behavior](https://learn.microsoft.com/en-us/windows/msix/desktop/desktop-to-uwp-behind-the-scenes) and [App Installer updates](https://learn.microsoft.com/en-us/windows/msix/app-installer/auto-update-and-repair--overview). [D]

The basic MSI path can use Windows SDK tooling. It does not require linking WiX or another installer framework into mdfile. [I]

#### Updates and signing

The toolkit already checks an update manifest, downloads assets through a caller-supplied transport and verifies SHA-256. [S] `mdshared-app/src/updater.rs:1–10`.

For the installed edition, I would have the update workflow verify the signed installer and run the installer for the upgrade. Verify the expected publisher as well as the downloaded file's hash. Retain a recovery path if the upgrade fails. Keep the optional elevated service under its protected installation directory. [I]

[Microsoft SignTool](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool) · [WinVerifyTrust](https://learn.microsoft.com/en-us/windows/win32/api/wintrust/nf-wintrust-winverifytrust)

#### Default handler and handover

Files' [SetFilesAsDefault.reg](https://github.com/Files-community/Files/blob/df29d75dc9514b3d0d0c9542fa5529bee0bf88bf/src/Files.App/Assets/FilesOpenDialog/SetFilesAsDefault.reg) confirms the basic convention used in S1. [S]

Do not copy a fixed registry restoration file. Keep the plan's lossless journal and conditional restoration. A user or another application may have changed the setting since mdfile wrote it. [I]

S1's Win+E and taskbar results came from Windows build 26100.1742. Some trigger attribution was worker-reported, and the native Explorer handoff showed re-entry. S2's revised non-agile shell object had not been retested. [M, S] `docs/spikes/s1-handler-keys.md:3–16`, `s2-show-in-folder.md:18–31`.

The existing toolkit already handles the difference between a sent `WM_COPYDATA` message and the posted messages that winit's normal hook sees. Use that code. [S] `mdshared-ui/src/handover.rs:1–11`.

The remaining difficulty is routing the request to a surviving window after another window closes. That belongs in W1b and mdfile's window-management work. [I]

#### Crash reporting, settings and accessibility

The toolkit already has unusually appropriate crash handling for a small file manager. It records a local text report and excludes filenames from its intended contextual information. [S] `mdshared-app/src/crash.rs:1–10`.

For harder faults, Windows supports [per-application local dumps](https://learn.microsoft.com/en-us/windows/win32/wer/collecting-user-mode-dumps). Enabling that facility requires administrative configuration. It should be optional. A dump can contain private information. [D, I]

Settings already use temporary files, a flush and rename. The session store also locks a stable sibling file because the settings file itself gets replaced. [S] `settings.rs:92–142`, `crates/mdfile-core/src/session/store.rs:53,150,194`.

AccessKit is enabled by default in `crates/mdfile/Cargo.toml:8–9`. The application already has accessible list-row machinery in `details/accessible.rs`. [S]

Keep it. Extend coverage to Tree, the conflict sheet, queue progress, palette, submenu navigation, split panes and keyboard focus. Avoid building accessibility nodes for every item in a 100,000-entry folder. [I]

---

## 3. What I would reject or leave out

The following table covers the remaining named candidates individually.

**Column key:** age is first published crate year, followed by repository contributor accounts and the number of recent commits containing AI-related markers. Dependency counts are approximate direct Windows counts. The size estimates describe a plausible use of each crate, not its download size. [S, I]

### Search, clipboard and Windows integration

| Candidate | Licence | Year / contributors / AI markers [S] | Direct deps | Added KB [I] | Verdict [I] |
|---|---|---:|---:|---:|---|
| [`ignore` 0.4.35](https://crates.io/crates/ignore) | MIT option | 2016 / 446 / 0 | 8 | 150–500 | Reject for ordinary walking. Source-code filtering and extra dependencies. |
| [`globset` 0.4.22](https://crates.io/crates/globset) | MIT option | 2016 / 446 / 0 | 5 | 50–250 | Existing Sprawl wildcard matching fits the query language. |
| [`nucleo-matcher` 0.3.1](https://crates.io/crates/nucleo-matcher) | MPL-2.0 | 2023 / 17 / 0 | 1–2 | 25–100 | Good matcher, but duplicates the toolkit. Latest stable matcher release inspected was February 2024. |
| [`clipboard-win` 5.5.0](https://crates.io/crates/clipboard-win) | BSL-1.0 | 2015 / 6 / 0 of 57 | 1 | 5–15 | Outside licence list. Does not eliminate the OLE completion work. |
| [`arboard` 3.7.0](https://crates.io/crates/arboard) | MIT/Apache | 2020 / 69 / 0 | 3–4 | 15–500+ | Windows backend brings `clipboard-win`. Default image features add more. |
| [`drag` 2.2.0](https://crates.io/crates/drag) | MIT/Apache | 2023 / 20 / 0 | 6 | 25–90 | Primarily drag-out. Uses older Windows binding versions. |
| [`winsafe` 0.0.29](https://crates.io/crates/winsafe) | MIT | 2019 / 24 / 0 | 0 | 10–80 | Useful examples. A second Windows abstraction is unnecessary. |
| [`blake3` 1.8.9](https://crates.io/crates/blake3) | Apache option | 2019 / 78 / 3 | 3 + build helper | 15–70 | Proven, but the requested SHA-256 is already available. |
| [`interprocess` 2.4.11](https://crates.io/crates/interprocess) | Apache or 0BSD | 2020 / 14 / 0 | 4 | 15–55 | Retain S4 and S5's existing pipes and access controls. |
| [`lnk` 0.7.0](https://crates.io/crates/lnk) | MIT | 2019 / 3 / 0 of 56 | 12 default | 80–300 | Too much parsing machinery. Open shortcut-panic report. |
| [`known-folders` 1.4.2](https://crates.io/crates/known-folders) | MIT/Apache | 2023 / 3 / 24 | 1 | 1–6 | A small wrapper around an API already available. |
| [`dirs` 7.0.0](https://crates.io/crates/dirs) | MIT/Apache | 2015 / 18 recent authors / 0 of 50 | 1 | 3–12 | Current repository is on Codeberg. Too little additional functionality. |
| [`winreg` 0.56.0](https://crates.io/crates/winreg) | MIT | 2015 / 18 / 0 | 2 | 5–25 | Good crate. The raw registry journal requires precise Windows behavior anyway. |
| [`windows-registry` 0.101.0](https://crates.io/crates/windows-registry) | MIT/Apache | 2024 / 84 / 0 | 3 | 5–20 | Microsoft-maintained, but its latest dependency family differs from the pinned one. |
| [`trash` 5.4.2](https://crates.io/crates/trash) | MIT | 2019 / 42 / 17 | 2 Windows | 10–40 | Repository confirmed archived. Continue replacing it. |

The application should keep the exact `windows` 0.62.2 line already used for DirectWrite. The registry now lists a newer 0.101.0 family. That is not a reason to mix a new set of bindings into this project. [S, I]

### Images, Unicode and settings

| Candidate | Licence | Year / contributors / AI markers [S] | Direct deps | Added KB [I] | Verdict [I] |
|---|---|---:|---:|---:|---|
| [`image` 0.25.10](https://crates.io/crates/image) | MIT/Apache | 2014 / 355 / 0 | 4 minimum, roughly 15 default | 300–2,000+ | Reject default features. Existing decoding and Windows cover the need. |
| [`image-webp` 0.2.5](https://crates.io/crates/image-webp) | MIT/Apache | 2024 / 21 / 0 | 2 | 80–200 | Possible later fallback if Windows coverage proves inadequate. |
| [`png` 0.18.1](https://crates.io/crates/png) | MIT/Apache | 2015 / 100 / 0 | 5 | 0 existing | Retain with the palette-panic fix. |
| [`zune-jpeg` 0.5.15](https://crates.io/crates/zune-jpeg) | MIT/Apache/Zlib | 2022 / 70 / 4 | 1 | 0 existing | Retain. Review changes through 0.5.17 and malformed-file reports. |
| [`icu_collator` 2.4.1](https://crates.io/crates/icu_collator) | Unicode-3.0 | 2021 / 159 / 26 | 9+ | 300–1,500+ | Licence and size. Explorer compatibility still requires Windows testing. |
| [`icu_casemap` 2.4.0](https://crates.io/crates/icu_casemap) | Unicode-3.0 | 2023 / 159 / 26 | 7+ | 100–500 | Same objection. |
| [`unicode-normalization` 0.1.26](https://crates.io/crates/unicode-normalization) | MIT/Apache **and** Unicode-3.0 | 2015 / 33 / 0 | 1 | 0 existing | Already used. Needs a licence decision. |
| [`unicode-casefold` 0.2.0](https://crates.io/crates/unicode-casefold) | MIT/Apache | 2016 / 1 / 0 of 10 | 0 | 15–60 | Archived, last release in 2016. |
| [`serde` 1.0.230](https://crates.io/crates/serde) | MIT/Apache | 2014 / 181 / 0 | 1 plus optional derive | 5–40 before format | Proven, but no reason to redesign settings around it. |
| [`toml` 1.2.3](https://crates.io/crates/toml) | MIT/Apache | 2014 / 156 / 0 | 6 default | 80–300 | Too expensive for the existing settings requirements. |
| [`miniserde` 0.1.46](https://crates.io/crates/miniserde) | MIT/Apache | 2018 / 7 / 0 | 3 | 15–60 | Interesting if JSON becomes mandatory. Unneeded today. |
| [`nanoserde` 0.2.1](https://crates.io/crates/nanoserde) | MIT/Apache | 2020 / 36 / 0 | 1 derive default | 10–50 | Existing settings and journal formats make it redundant. |

`image` deserves special caution. Its default configuration enables numerous formats and parallel processing. Its native AVIF decoding path adds `mp4parse` and `dav1d`. Its ordinary AVIF feature includes `ravif`, an encoding dependency that does not by itself solve general AVIF decoding. [S] [image feature list](https://docs.rs/crate/image/0.25.10/features).

Do not bring an entire imaging stack into the application for a handful of thumbnail formats. [I]

### Disk reading, updating and diagnostics

| Candidate | Licence | Year / contributors / AI markers [S] | Direct deps | Added KB [I] | Verdict [I] |
|---|---|---:|---:|---:|---|
| [`ntfs` 0.4.0](https://crates.io/crates/ntfs) | MIT/Apache | 2022 / 4 / 0 | 10 | 100–350 | Last stable release June 2023. Duplicates Sprawl's specialized reader. |
| [`mft` 0.11.0](https://crates.io/crates/mft) | MIT/Apache | 2019 / 10 / 71 | 14+ | 250–1,000 | Forensic-oriented dependencies and heavy recent Codex involvement. Reject. |
| [`usn-journal-rs` 0.5.0](https://crates.io/crates/usn-journal-rs) | MIT | 2025 / 1 / 31 | 5 | 30–150 | Too new, single contributor and substantial AI markers. |
| [`self_update` 1.4.0](https://crates.io/crates/self_update) | MIT | 2017 / 33 / 0 | 9 minimum, more default | 500–2,000+ | Networking, archives and regex duplicate existing work. |
| [`velopack` 1.2.161](https://crates.io/crates/velopack) | MIT | 2024 / 174 / 20 | 21 | 300–1,500+ | Additional updater and installation architecture. |
| [`crash-handler` 0.8.1](https://crates.io/crates/crash-handler) | MIT/Apache | 2022 / 17 / 0 | About 4 | 15–60 | Toolkit already handles common failures. |
| [`minidumper` 0.11.0](https://crates.io/crates/minidumper) | MIT/Apache | 2022 / 17 / 0 | About 9 | 100–500 | Use optional Windows diagnostics first. |
| [`fluent-bundle` 0.16.0](https://crates.io/crates/fluent-bundle) | MIT/Apache | 2019 / 50 / 0 | 8 | 80–300 | Capable localisation library. Too costly for an initial small message catalogue. |

All rejected crates are candidates for lazy use only if reconsidered. Static Rust code still affects the executable even when its functions are called late. The NTFS and journal alternatives would belong exclusively in `mdindex.exe`. [I]

---

## 4. Provenance, AI involvement and open reliability issues

### How I checked

I read crates.io registry data, the sparse registry index, GitHub repository metadata, contributor pagination, release records and recent commit messages. I also searched open issue titles for crash, panic, corruption and data-loss terms. For `dirs`, I checked the current Codeberg repository. [S]

The commit screen looked for Anthropic addresses, Claude, Codex, Copilot, ChatGPT and Gemini in recent commit messages and author information. The normal sample was the latest 100 commits. Shorter histories were inspected in full where indicated. [S]

Contributor counts include GitHub accounts and can include automation. Large repositories share those contributors across multiple components. I also inspected leading contributors and the history of particularly important individual files.

**A zero is not an AI-free certificate.** A marker may describe a review, an automated suggestion or documentation. An unmarked commit may also have been generated. [I]

### Release and maintenance evidence for the leading crates

| Project | Stable release history inspected [S] | Recent activity [S] | Assessment [I] |
|---|---|---|---|
| `regex` | 166 stable versions, through 1.13.2 | November 2026 | Established. The AI marker explicitly referenced a Codex review. |
| `walkdir` | 44 stable versions, through 3.1.1 | December 2026 | Established. Compare the version already locked before upgrading. |
| `ignore` | 51 stable versions, through 0.4.35 | November 2026 | Established but poorly matched to file-manager defaults. |
| `windows-service` | 10 stable versions, through 0.8.1 | December 2026 repository activity | Strong candidate for the optional service. |
| `memmap2` | 35 stable versions, through 0.9.12 | November 2026 | Strong candidate. Small Windows dependency surface. |
| `notify` | 64 stable versions, through 9.0.1 | December 2026 | Mature project with a licence conflict. |
| `blake3` | 48 stable versions, through 1.8.9 | December 2026 | Established. Unnecessary algorithm change here. |
| `png` | 56 stable versions, through 0.18.1 | December 2026 | Mature, with a specific outstanding release concern. |
| `zune-jpeg` | 47 stable versions, through 0.5.17 | December 2026 | Reasonable existing dependency with continuing decoder maintenance. |
| AccessKit | 43 stable core versions, through 0.25.2 | December 2026 | Keep the toolkit integration. |

### Important open reports

These are reported upstream problems, not reproduced mdfile failures. [D]

| Project | Report | Consequence for mdfile [I] |
|---|---|---|
| PNG | [#721 — 0.18.1 still panics on malformed palettes](https://github.com/image-rs/image-png/issues/721), [merged fix #682](https://github.com/image-rs/image-png/pull/682) | Highest-priority dependency review. Retain worker containment and require a fixed revision. |
| Zune | [#218 — JPEG panic](https://github.com/etemesi254/zune-image/issues/218), [#384 — memory panic](https://github.com/etemesi254/zune-image/issues/384) | Check affected versions and decoder paths before upgrading. |
| image-webp | [#215 — animation frame panic](https://github.com/image-rs/image-webp/issues/215), [#182 — malformed frame panic](https://github.com/image-rs/image-webp/issues/182) | Additional reason to prefer isolated Windows decoding. |
| Files | [#19356 — server crash on damaged images](https://github.com/Files-community/Files/issues/19356) | A process boundary needs a working watchdog and recovery. |
| Files | [#19353 — dragging between panes can crash](https://github.com/Files-community/Files/issues/19353) | Borrow techniques selectively. Preserve S3's regression tests. |
| regex | [#1265 — fuzzing assertions](https://github.com/rust-lang/regex/issues/1265), [#1155 — cache reset panic](https://github.com/rust-lang/regex/issues/1155) | Test exact selected features and query limits. These reports do not establish a failure in ordinary Sprawl queries. |
| notify | [#384 — recursive changes on a share](https://github.com/notify-rs/notify/issues/384) | An older-version report. Retain periodic reconciliation and offline handling. |
| BLAKE3 | [#611 — x86 AVX-512 crash](https://github.com/BLAKE3-team/BLAKE3/issues/611) | Report concerns 32-bit x86. No reason to characterize it as a general x64 failure. |
| windows-rs | [#5442 — mixed shell32 delay-load imports](https://github.com/microsoft/windows-rs/issues/5442) | Avoid introducing untested DLL delay-load tricks to meet startup targets. |
| lnk | [#24 — panic parsing a shortcut](https://github.com/lilopkins/lnk-rs/issues/24) | Prefer the Windows shell. |
| crash-handling | [#82 — crash-handler hang](https://github.com/EmbarkStudios/crash-handling/issues/82) | Avoid additional failure-handling complexity without a demonstrated need. |
| Fluent | [#389 — resource parser panic](https://github.com/projectfluent/fluent-rs/issues/389) | Validate language resources if Fluent is later adopted. |

The targeted issue-title searches returned no matching open issue for `walkdir`, `windows-service`, `memmap2`, `nucleo`, `clipboard-win` or Yazi. [D] That is limited evidence, not a reliability guarantee.

### AI involvement that changes my recommendation

| Repository | Observed evidence [S] | Recommendation [I] |
|---|---|---|
| [omerbenamram/mft](https://github.com/omerbenamram/mft/commits/7ea2dafadc/) | 71 of 100 recent commits matched. Recent merge history includes Codex branches. | Reject for the production disk reader. |
| [wangfu91/usn-journal-rs](https://github.com/wangfu91/usn-journal-rs/commits/27987c6095/) | One contributor, 31 of 100 matches, including Codex release work. | Reject. |
| [Known folders](https://github.com/artichoke/known-folders-rs/commits/3777621518/) | Three contributors, 24 of 100 matches. | No benefit sufficient to justify adoption. |
| [PowerToys](https://github.com/microsoft/PowerToys/commits/956d363754/) | 65 of 100 matches. Both commits on the inspected New+ icon utility contained Copilot-related text. | Behaviour and testing reference only for that component. |
| [trash-rs](https://github.com/Byron/trash-rs) | 17 of 100 matches and repository archived. | Continue retirement. |
| [notify](https://github.com/notify-rs/notify/commit/a9c5118) | One marker mentioning Claude co-authorship among 100 commits. Long prior maintenance history. | This marker alone does not disqualify the project. The licence does. |

None of these decisions relies on stars.

---

## 5. Reference applications

| Application | Licence and history [S] | Best use [I] |
|---|---|---|
| [Files](https://github.com/Files-community/Files/tree/df29d75dc9514b3d0d0c9542fa5529bee0bf88bf) | MIT, 2019, 317 contributors, 0/100 | Primary external reference for context menus, icons, pins and Explorer integration. |
| [Windows-classic-samples](https://github.com/microsoft/Windows-classic-samples/tree/434f6002bdf9cf9829406c3ff2b33387982d6168) | MIT, 2015, 15 contributors, 1/56 | Primary external reference for OLE and Windows API usage. |
| [Yazi](https://github.com/sxyazi/yazi/tree/cc02615c7cfba9371273e16b911bfa0776f55a16) | MIT, 2023, 187 contributors, 0/100 | Recycle Bin shell code and operation UI ideas. |
| [PowerToys](https://github.com/microsoft/PowerToys/tree/956d363754a5f3b2fb8bc5a2fdcc3c41fe4c0707) | MIT, 2019, 411 contributors, 65/100 | Test scenarios, icon caching concepts and shell extension behaviour. |
| [winsafe](https://github.com/rodrigocfd/winsafe/tree/be6fb1f12acd6c0555d660e4a7a8786606ace00a) | MIT, 2019, 24 contributors, 0/100 | Readable Rust examples for COM callback lifetimes and shell links. |
| [Explorer++](https://github.com/derceg/explorerplusplus/blob/f955bf46761085f3f5b1cf1c8c961ecc0b08f530/LICENSE) | **GPL-3.0**, 2013 repository, 16 contributors, 0/100 | Behaviour comparison only. Do not copy code. |
| [Double Commander](https://github.com/doublecmd/doublecmd/blob/c8da70d6ae8210d3161a754122c50e754a16f21f/LICENSE.md) | **GPL-2.0**, 2018 GitHub repository, 72 contributors, 0/100 | Behaviour comparison only. Do not copy code. |

The following are particularly useful supplementary source files.

- [Microsoft DragDropVisuals.cpp](https://github.com/microsoft/Windows-classic-samples/blob/434f6002bdf9cf9829406c3ff2b33387982d6168/Samples/Win7Samples/winui/shell/appplatform/DragDropVisuals/DragDropVisuals.cpp) demonstrates shell drag visuals and target handling. [S]
- [Microsoft ThumbnailProvider.cpp](https://github.com/microsoft/Windows-classic-samples/blob/434f6002bdf9cf9829406c3ff2b33387982d6168/Samples/Win7Samples/winui/shell/appplatform/UsingThumbnailProviders/ThumbnailProvider.cpp#L80-L95) illustrates retrieving pixels from an installed thumbnail provider. [S]
- [Microsoft Media Foundation video thumbnail sample](https://github.com/microsoft/Windows-classic-samples/blob/434f6002bdf9cf9829406c3ff2b33387982d6168/Samples/Win7Samples/multimedia/mediafoundation/VideoThumbnail/Thumbnail.cpp#L290-L320) demonstrates reading a video frame. [S]
- [winsafe's IDropTarget callback implementation](https://github.com/rodrigocfd/winsafe/blob/be6fb1f12acd6c0555d660e4a7a8786606ace00a/src/ole/com_impls/idroptarget.rs#L13-L80) is a useful Rust reference. [S]
- [winsafe's IShellLink implementation](https://github.com/rodrigocfd/winsafe/blob/be6fb1f12acd6c0555d660e4a7a8786606ace00a/src/shell/com_interfaces/ishelllink.rs#L11-L60) illustrates shortcut interface calls. [S]
- [PowerToys' menu lifecycle tests](https://github.com/microsoft/PowerToys/blob/956d363754a5f3b2fb8bc5a2fdcc3c41fe4c0707/src/common/UnitTests-CommonUtils/ContextMenuLifecycle.Tests.cpp#L296-L340) offer useful timeout and shutdown test ideas. [S]

For any implementation copied or substantially translated from an MIT project, preserve its copyright and licence notice. Check the individual file as well as the repository licence. [D, I] [Microsoft samples licence](https://github.com/microsoft/Windows-classic-samples/blob/434f6002bdf9cf9829406c3ff2b33387982d6168/LICENSE) · [Files licence](https://github.com/Files-community/Files/blob/df29d75dc9514b3d0d0c9542fa5529bee0bf88bf/LICENSE-MIT)

---

## 6. Conflicts with the brief and plan

### 6.1 Existing licences need attention now

These are actual manifest declarations I inspected. [S]

| Dependency | Licence | Where |
|---|---|---|
| `notify` 9.0.0 | **CC0-1.0** | Registry `notify-9.0.0/Cargo.toml:39` |
| `xxhash-rust` 0.8.21 | **BSL-1.0** | Registry `xxhash-rust-0.8.21/Cargo.toml:42`, brought by `notify` |
| `unicode-normalization` 0.1.26 | (MIT or Apache) **and Unicode-3.0** | Registry manifest line 50, toolkit `mdshared-ui/Cargo.toml:20` |
| `unicode-ident` 1.0.27 | (MIT or Apache) **and Unicode-3.0** | Registry manifest line 36, generally used in compiler-side dependency chains |

The first three are particularly relevant. `notify` and `unicode-normalization` are declared by the toolkit. `mdfile-core` also directly depends on `notify`. Whether all functions survive final linking requires a build-level audit, which I did not perform. [S]

`notify` 9.0.1 was released on 19 December. It retains CC0. Its release includes a `windows-sys` dependency change, with most listed fixes covering other platforms. [D] [Release notes](https://github.com/notify-rs/notify/releases/tag/notify-9.0.1)

**My recommendation:** if the whitelist is literal, replace the Windows watcher backend with direct [ReadDirectoryChangesW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-readdirectorychangesw) calls and reuse the toolkit's existing event coalescing, recovery and periodic reconciliation. Remove the Windows dependency on `notify` after parity is established. [I]

If the owner permits CC0, Boost and Unicode data licences, keeping the existing watcher is reasonable. Avoid changing the pinned version solely because a patch appeared yesterday. [I]

This was a targeted dependency review, not a complete legal audit of every transitive package.

### 6.2 The size budget is already extremely tight

| Remaining area | Working allowance I would reserve [I] |
|---|---:|
| M2 finishing work | 25–60 KB |
| M3 operations, UI and recovery | 90–220 KB |
| M4 search excluding the regex engine | 40–100 KB |
| M4 regex engine | 250–850 KB |
| M5 shell integration | 60–150 KB |
| M6 window integration and release work | 50–150 KB |
| **Indicative total** | **515–1,530 KB** |

These figures overlap in places and should not be treated as a build prediction. They show the scale of the risk. [I]

With only 320 KB left, **there is no credible basis today for promising a complete 6 MB executable**. The earlier S8 executable was 3.212 MB, but that was a much smaller experimental application. [M] `PLAN.md:93–110`.

I would establish an incremental release-size report before M3 grows substantially. Measure the actual contributions of F1b, AccessKit, text rendering, JPEG, PNG, notifications and regex. Look for duplicated implementations, unused feature flags and repeated generated code before considering any feature change. [I]

The first experiment should be **full Sprawl query support in the current mdfile build**. This is the most important unknown for the size target.

### 6.3 The plan is behind the toolkit in several places

| Plan assumption | Current source evidence [S] |
|---|---|
| F4 volumes still open | Done in toolkit `ROADMAP.md:128`. |
| W12 window placement still open | Done in `ROADMAP.md:85`. |
| Tree needs a new model | A substantial projection exists in `mdfile-core/src/treelist.rs`. |
| Thumbnail cache still to integrate | Grid thumbnail workers and a 24 MB budget already exist. |
| Accessibility mainly an M6 concern | AccessKit is already enabled by default. |
| Key editor needs shortcut infrastructure | `commands.rs` already supports conflict detection and user overrides. |
| F7 shell menu deferred in toolkit | The owner's later brief explicitly requires it. The brief wins. |
| L9 file clipboard awaiting design | Toolkit `ROADMAP.md:104` already records the decision for hand-written formats. |

The toolkit's `tree::FileTree` remains unsuitable for the main browser because it reads synchronously and has a row cap. The plan already recognizes this at `PLAN.md:948–950`. [S]

### 6.4 The cross-volume move wording needs precision

The current plan distinguishes mandatory confirmation after flushing from a complete content comparison, which is optional between local drives. [S] `PLAN.md:666–673`.

The owner's later decision requires the destination to be checked before deletion. The previous independent review identifies this as the highest-risk operation. [S] `docs/research/astra-fileops-review-20261220.md:26–62`.

I would document exactly which checks establish a successful local cross-volume move. A successful API return alone should never authorize deletion. Any uncertainty about the source, destination, flush or device identity must retain the original. [I]

### 6.5 Some toolkit components also need provenance review

The toolkit's own roadmap identifies its original F1 directory listing work as AI-written and reviewed. [S] `ROADMAP.md:124`.

The owner has explicitly chosen the toolkit. I would keep that choice and apply the same independent testing and review standard to its safety-critical components that applies to third-party code. [I]

---

## 7. Decisions only the owner can make

I found four genuine policy decisions. None requires reopening the established copy, Recycle Bin, search, journal or UI choices.

| Decision | My recommendation [I] |
|---|---|
| **Are CC0, Boost-1.0 and Unicode-3.0 acceptable exceptions?** | Decide explicitly. Without exceptions, replace or remove the affected Windows dependencies. |
| **If the complete release exceeds 6 MB despite optimization, which distribution forms are acceptable?** | Keep the 6 MB target and measure first. If necessary, consider a separately distributed component while preserving all features and the service-free search experience. |
| **Must every thumbnail format work on a clean Windows installation without optional codecs?** | Use installed Windows providers by default. State clearly when a missing codec prevents a preview. |
| **Are external installer-authoring tools with other licences permitted when their code is absent from mdfile.exe?** | Permit separately reviewed build tools. Otherwise use Windows SDK installer tools directly. |

The provisional Tree expansion behaviour can remain unchanged until the owner tries the build, as already agreed in the brief. [S]

---

## 8. Sources read

### Local project material

- `docs/BRIEF.md` — owner decisions and amendments.
- `docs/PLAN.md:66–113,136–166,308–465,502–950,955–1106,1125–1209`.
- `docs/research/astra-fileops-review-20261220.md` — destructive-operation safety findings.
- `docs/research/COMPARISON.md` — previous research structure and decisions.
- The S1–S8 spike reports and selected implementation files, particularly `s3-ole`, `s4-menu`, `s5-service` and `s7-bin-pins`.
- Workspace `Cargo.toml`, `Cargo.lock`, individual crate manifests and the current listing, Tree, session, grid, shell-address, trace and accessibility code.
- Pinned toolkit `docs/ROADMAP.md`, crate manifests and relevant `mdshared-app`, `mdshared-ui` and `mdshared-text` modules.
- Sprawl `ca0a33f8a9`, particularly `sprawl-core/src/query.rs`, `filter.rs`, `mft.rs` and its manifest.
- Yazi `cc02615`, particularly `yazi-fs/src/trash/windows`.

### External dependency and repository records

The individual crate links in section 3 lead to their registry records. Additional primary sources used for the recommended dependencies include:

- [Rust regex repository](https://github.com/rust-lang/regex/tree/fde4946d4a) and [registry history](https://crates.io/crates/regex/versions).
- [Walkdir repository](https://github.com/BurntSushi/walkdir/tree/b060d3a17d) and [registry history](https://crates.io/crates/walkdir/versions).
- [Mullvad Windows service repository](https://github.com/mullvad/windows-service-rs/tree/82fe85adb2) and [registry history](https://crates.io/crates/windows-service/versions).
- [memmap2 repository](https://github.com/RazrFalcon/memmap2-rs/tree/9f87fbc765) and [registry history](https://crates.io/crates/memmap2/versions).
- [Notify repository](https://github.com/notify-rs/notify/tree/cfefc6f5b6) and [registry history](https://crates.io/crates/notify/versions).
- [AccessKit repository](https://github.com/AccessKit/accesskit/tree/0e67cb5505).
- [Microsoft Windows Rust bindings](https://github.com/microsoft/windows-rs/tree/1db473b25b).
- [WiX licence](https://github.com/wixtoolset/wix/blob/2ff75ae8837ddc5957a175ade87df5cd67e7b6f3/LICENSE.TXT) and [Inno Setup licence](https://github.com/jrsoftware/issrc/blob/8d41ff13ea9aed6c7be42a6d48ff3f0d5723eacb/license.txt).

### Research limitations

I performed a read-only source and documentation review. I did not build, install, benchmark or execute any project. I did not change the registry, settings, files or Recycle Bin. No repositories were cloned, and no files were created or modified.

The dependency size ranges remain engineering estimates. The AI and issue searches are bounded historical checks. Neither can establish an absence of undisclosed AI work or undiscovered defects.

**Bottom line:** borrow Microsoft's OLE techniques, Files' shell and pin-handling techniques, and the mature service and mapping crates. Keep exploiting the toolkit and Sprawl. Resolve the existing licence mismatch and measure regex size before committing the remaining executable budget.