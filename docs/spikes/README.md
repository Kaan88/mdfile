# M0 spike results

Windows status as of 2026-12-14. [PLAN §9](../PLAN.md#9-milestones) defines each spike's
acceptance checks. S1–S8 completed their Windows runs. S1 and S2 ran in a disposable VM.
The linked pages record the workload, Windows build, evidence and outstanding checks.

| Spike | Status | Result |
|---|---|---|
| S1 handler registry keys | Done in the VM (2026-12-14); some cells worker-reported; harness not for reuse | [S1 result](s1-handler-keys.md) |
| S2 “show in folder” | Done in the VM (2026-12-14); some cells worker-reported; harness not for reuse | [S2 result](s2-show-in-folder.md) |
| S3 OLE drag and drop | **Windows run complete.** Deferred drag-in and drag-out and patched outbound Explorer Copy passed, including the revised ticks-off retest. Full Risk 3 acceptance still needs a logged four-second hold over a lit row and the completed-work full-queue repaint regression in M5. Further owner checks include inline and patched drag-in, modifiers, Esc and non-Copy outbound effects. | [S3 result](s3-ole.md#5-windows-result) |
| S4 merged context menu | **Windows run complete.** The drive root returned a tree and 19 of 20 review selections timed out. The traces identified Google Drive in the captured stalls. The owner saw the native popup work with Google Drive quit. An owner rerun is optional. F7 acceptance still requires repeated installed-extension runs, classic-menu comparison for stalled selections, and native popup keyboard, focus and dismissal checks. | [S4 result](s4-menu.md) |
| S5 index service | **Windows run done. M4 checks open** — Run 3 passed the short installed scenario, including offline and live replay. Warm replies were ~31 ms median, and [after-reboot removal](s5-index.md#after-reboot-removal-check) was clean. M4 still needs the 24-hour replay, genuine journal reset or wrap, and deliberate memory-ceiling refusal. | [S5 result](s5-index.md#third-phase-b-run-on-2026-12-14) |
| S6 several windows | **Done** — One winit loop painted, resized and closed three Windows HWNDs with client-pixel verification. A second `host::run` returned `RecreationAttempt`. The production W1b refactor is sized. | [S6 result](s6-windows.md) |
| S7 Recycle Bin and Quick access | **Windows fixture run complete.** Pin and unpin were independently confirmed. The inventory compared bin name sets and observed pin paths and counts. Restore after restart and a live end-to-end run of the hardened harness remain open. M3 carries the policy, quota, interruption, restore-collision and hard-link alias tests. M5 carries locale-independent pin classification and reread. | [S7 result](s7-bin-pins.md) |
| S8 lean baseline | **Quiet warm Windows runs done** — The mdview comparison is complete. The five 1,000-entry after-reboot starts and the separate five-boot 100,000-entry series remain open, along with Flushed mode (needs RAMMap) and the thumbnail grid. | [S8 result](s8-lean.md) |

The [S3 reading notes](s3-drag-out.md), [S6 pointer](s6-several-windows.md) and [S8 headless pointer](s8-lean-baseline.md) link to the consolidated results.

## Findings folded into PLAN.md

All 15 proposals were folded into [PLAN.md](../PLAN.md) on 2026-12-14.

1. **S8 lean targets and F1b** — [§1 targets and measured baselines](../PLAN.md#lean-targets-and-how-each-is-measured), [§5.3 listing model](../PLAN.md#53-the-listing-model-100000-entries), §6 F1b, [§9 M1](../PLAN.md#m1-broken-into-tasks) and [M2 grid measurement](../PLAN.md#follow-up-tasks-from-m0). [S8 results](s8-lean.md#phase-2-on-windows)
2. **S5 Sprawl extraction** — [§5.5 shared crates and local time](../PLAN.md#55-search-the-walk-by-default-an-optional-on-demand-index-service) and [§9 M4](../PLAN.md#follow-up-tasks-from-m0). [S5 portability notes](s5-index.md#what-it-shows)
3. **S5 query and restart timing** — [§1 targets](../PLAN.md#lean-targets-and-how-each-is-measured), [§5.5 startup and reply measurements](../PLAN.md#55-search-the-walk-by-default-an-optional-on-demand-index-service) and §9 M4. [S5 run 3](s5-index.md#third-phase-b-run-on-2026-12-14)
4. **S5 unelevated journal access** — [§5.5 NTFS probes and the service's role](../PLAN.md#55-search-the-walk-by-default-an-optional-on-demand-index-service). [S5 NTFS probes](s5-index.md#unelevated-ntfs-probes)
5. **S3 host drop-target switch and modal OLE** — [§6 row 15](../PLAN.md#6-toolkit-work-in-the-order-mdfile-needs-it), [§7 drag and drop](../PLAN.md#7-windows-integration) and §9 M5. [S3 live retest](s3-ole.md#modal-redraw-refinements-2026-12-14)
6. **S4 merged menu and helper** — §1 helper lifetime, §5.2 helper process, §6 F7, [§7 menu design](../PLAN.md#7-windows-integration), §8 risk 4 and [§9 M5](../PLAN.md#follow-up-tasks-from-m0). [S4 follow-ups](s4-menu.md#open-questions-and-plan-proposals)
7. **S6 W1b and Win+E routing** — §3.11 Settings, §5.2 state and lifecycle, §6 W1b, [§8 risk 12](../PLAN.md#8-risks-ranked) and [§9 M1, W1b and M6](../PLAN.md#9-milestones). [S6 sizing](s6-windows.md#size-and-implementation-order)
8. **S7 bin tickets and recovery** — §3.8 Undo, [§5.4 operation engine](../PLAN.md#54-the-operation-engine-f3-in-the-toolkit), §6 F3 and [§9 M3](../PLAN.md#follow-up-tasks-from-m0). [S7 bin follow-ups](s7-bin-pins.md#proposed-planmd-changes)
9. **S7 Quick access pins** — [§7 Quick access sync](../PLAN.md#7-windows-integration), §8 risk 11 and [§9 M5](../PLAN.md#follow-up-tasks-from-m0). [S7 pin follow-ups](s7-bin-pins.md#proposed-planmd-changes)
10. **S5 index file and memory budget** — [§5.5 measured size, private commit and memory refusal](../PLAN.md#55-search-the-walk-by-default-an-optional-on-demand-index-service) and [§9 M4](../PLAN.md#follow-up-tasks-from-m0). [S5 memory evidence](s5-index.md#third-phase-b-run-on-2026-12-14)
11. **S3 modal repaint recovery** — [§6 row 18](../PLAN.md#6-toolkit-work-in-the-order-mdfile-needs-it), §7 drag and drop, §8 risk 3 and [§9 M5 full-queue regression](../PLAN.md#follow-up-tasks-from-m0). [S3 toolkit follow-up](s3-ole.md#modal-redraw-refinements-2026-12-14)
12. **S5 replay and saved-index restart** — [§5.5 replay and snapshot design](../PLAN.md#55-search-the-walk-by-default-an-optional-on-demand-index-service) and [§9 M4 acceptance](../PLAN.md#follow-up-tasks-from-m0). [S5 replay follow-up](s5-index.md#journal-failure-follow-up)

<a name="new-plan-proposals"></a>

### Proposals 13–15 folded on 2026-12-14

13. **S1 shared launch intent** — [§3.11 Settings](../PLAN.md#311-settings-mockup-18), [§7 registry routing](../PLAN.md#7-windows-integration), [§9 S1](../PLAN.md#m0-broken-into-tasks), [§9 M6](../PLAN.md#follow-up-tasks-from-m0) and [§10 owner answer](../PLAN.md#10-questions-for-the-owner). Both inputs follow the existing setting. The matching launch fields were observed only on build 26100.1742 under worker-reported attribution. [S1 route evidence](s1-handler-keys.md)
14. **S1 native namespace handoff** — [§7 Explorer handoff and handler-switch safety](../PLAN.md#7-windows-integration) and [§9 M6](../PLAN.md#follow-up-tasks-from-m0). Test verified native window selection, the zero-window case and bounded re-entry, with registry rollback and read-back checks. [S1 Explorer handoff](s1-handler-keys.md#explorer-handoff)
15. **S2 folder identity and selection** — [§7 Show in folder](../PLAN.md#7-windows-integration), [§9 S2](../PLAN.md#m0-broken-into-tasks) and [§9 M6](../PLAN.md#follow-up-tasks-from-m0). Cover path strings and raw folder PIDLs, cold and warm selection, independent revocation and native `explorer /select,` behavior. [S2 result](s2-show-in-folder.md)
