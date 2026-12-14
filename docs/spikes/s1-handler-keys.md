
# S1 — Folder handler keys

Original run `M0-S1S2-20261214` in the offline VirtualBox guest `mdfile-s1s2`. The worker recorded Windows 11 Enterprise LTSC 2024 Evaluation, build **26100.1742**, and **100%** scaling at 1024 × 768. The [manifest](../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/manifest.json) records original guest write times and SHA-256 hashes. Log timestamps are UTC Unix seconds with milliseconds.

The worker exercised the three PLAN §7 per-user commands with empty `REG_SZ DelegateExecute`. The original baseline and installed snapshots, route-tagged desktop outcomes and screenshots did not survive. The [last desktop outcome][outcome] survived. The [recovery registry snapshot][registry] confirms the three commands were absent in Registry64 at recovery. The original harness did not explicitly pin its registry view.

| Route | Captured launch fields | Handoff | Native result after key removal |
|---|---|---|---|
| Win+E, Explorer windows closed (**worker-reported** trigger) | [No arguments and Explorer parent][first-pair]; [second pair][second-pair]. Trigger and session labels: **worker-reported, evidence unavailable**. | [Handoff not attempted][first-pair] | [Final outcome records Explorer Home][outcome]. Win+E input attribution: **worker-reported, evidence unavailable**. |
| Pinned Explorer button, Explorer windows closed (**worker-reported** trigger) | [Identical raw command line, parsed arguments and parent][first-pair] within each [pair][second-pair]. Trigger and session labels: **worker-reported, evidence unavailable**. | [Handoff not attempted][second-pair] | Explorer Home: **worker-reported, evidence unavailable**. |
| Run box, local folder (**worker-reported** trigger) | [Folder argument logged for run folder][run-folder] | [Handoff not attempted][run-folder] | Exact folder opened: **worker-reported, evidence unavailable**. |
| Edge Open downloads folder | [Folder argument logged for Downloads, parent msedge.exe][edge] | [Handoff not attempted][edge] | Downloads opened: **worker-reported, evidence unavailable**. |
| Edge local `file://` folder link | Directory index rendered, no stub launch observed within about two seconds: **worker-reported, evidence unavailable**. | Handoff not attempted: **worker-reported, evidence unavailable**. | In-browser outcome at left. |
| Desktop folder shortcut (**worker-reported** trigger) | [Folder argument logged for shortcut folder][shortcut] | [Handoff not attempted][shortcut] | Exact folder opened: **worker-reported, evidence unavailable**. |
| Run box, Control Panel (**worker-reported** trigger) | [Namespace argument logged, including the literal backslash-zero suffix][panel] | [One re-entry logged 7 ms after BrowseObject success, then guard hit][panel]. No native window opened during six seconds: **worker-reported, evidence unavailable**. | All Control Panel Items opened: **worker-reported, evidence unavailable**. |
| Desktop Recycle Bin | [Namespace argument logged][bin] | [One re-entry logged 6 ms after BrowseObject success, then guard hit][bin]. No native window opened during six seconds: **worker-reported, evidence unavailable**. | Recycle Bin opened: **worker-reported, evidence unavailable**. |
| In-place Control Panel probe | [Explicit same-window argument logged][same-panel] | [BrowseObject success logged][same-panel] and [no matching re-entry in the retained trace][same-tail]. Native window visible after about 1.75 s: **worker-reported, evidence unavailable**. | See Control Panel route above. |
| In-place Recycle Bin probe | [Explicit same-window argument logged][same-bin] | [BrowseObject success logged][same-bin] and [no matching re-entry in the retained trace][same-tail]. Native window visible after about 1.75 s: **worker-reported, evidence unavailable**. | See Recycle Bin route above. |

The launch log contains two pairs of no-argument launches on build **26100.1742**. Within each pair, the raw command line, empty argument list and Explorer parent name and PID match. The worker attributed each pair to Win+E and the pinned Explorer button. The retained log does not identify either trigger. Under that worker-reported attribution, the two routes were indistinguishable in the captured fields. On 2026-12-14 the owner decided that both share one route and follow the existing setting when mdfile already has a window open (**new tab** by default, or **new window**). [Proposal 13](README.md#new-plan-proposals)

## Explorer handoff

The new-window probe used `FindWindowSW(SWC_DESKTOP)`, `SID_STopLevelBrowser` and `BrowseObject(SBSP_ABSOLUTE | SBSP_NEWBROWSER)`. It re-entered the stub once per target and opened neither namespace within the worker's six-second observations. The logs capture success, the second launch and both guard hits. The native-window absence observations are **worker-reported, evidence unavailable**. The guard stayed active for five seconds after the call.

The in-place probe used `IShellWindows::Item(0)` on the one pre-opened native `explorer.exe C:\Windows` window and called `BrowseObject(SBSP_ABSOLUTE | SBSP_SAMEBROWSER)`. The `IWebBrowser2.Navigate2` error trial and the visual namespace checks are **worker-reported, evidence unavailable**. [BrowseObject reference](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-ishellbrowser-browseobject)

## Cleanup and open checks

The [last desktop outcome][outcome] records zero Explorer buttons after the test pin was removed, Explorer Home, all three command keys absent and a driver stop request. The [recovery inventory](../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/recovery-inventory.json) confirms the scheduled driver task was removed and no guard markers remained. Firefox and VS Code stayed installed. The installers, browser profiles, local page, folder and Downloads fixtures, and logs remain in the guest. The worker removed the test desktop shortcut. The [recovery desktop](../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/recovery-desktop-candidate.png) shows the guest without the test shortcut or pinned Explorer button.

**Harness fixes — fixed, not re-run.** The desktop driver and handler check and log the designated guest firmware UUID, and the stub checks the same UUID before logging or forwarding. The handler now pins HKCU Registry64, writes the value-kind/data baseline and intended writes to a flushed journal before editing, and uses the same compare-and-restore routine for failed installs and Remove. It continues past conflicts and prunes only recorded empty keys on the permitted paths. Registry compare and mutation are separate operations. A competing registry writer and interruption during install or rollback still need M6 coverage.

**Known rollback journal flaws.** PowerShell can deserialize a date-shaped `REG_SZ` as `DateTime`, and the comparator can treat strings that differ only by ignorable characters as equal. Windows PowerShell 5.1 can misread the BOM-less UTF-8 journal. A failed install rolls back all six planned values, including values it never touched, and deletes the journal without reading the registry back.

M6's handler switch requires lossless serialization of registry value types and data, ordinal comparison, and an explicit UTF-8 read. Rollback must cover only attempted mutations. Keep the journal until read-back verifies the resulting registry state.

The in-place probe assumes shell-window index zero, and its file marker can survive the process. M6 needs verified Explorer HWND selection and a process-lifetime re-entry guard. [Independent revocation verification](s2-show-in-folder.md#pidl-diagnostics-and-open-checks) with the S1 keys still installed remains open.

M6 still needs automatic handoff with zero native Explorer windows, selection of a native window among several, both settings with mdfile already open, explicit launch intents, the separate `explore` verb, uninstall and moved-exe recovery. [Harness](../../spikes/s1-handler-keys/README.md)

[first-pair]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L1-L2
[second-pair]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L30-L31
[run-folder]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L3
[shortcut]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L4
[edge]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L17
[panel]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L18-L21
[bin]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L22-L25
[same-panel]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L26-L27
[same-bin]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L28-L29
[same-tail]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L26-L31
[outcome]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/outcome.txt
[registry]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/recovery-registry64.json
