
# S2 — Show in folder

Original run `M0-S1S2-20261214` in the offline `mdfile-s1s2` guest. The worker recorded Windows 11 LTSC 24H2, build **26100.1742**, at **100%** scaling (1024 × 768), Edge 122.0.2365.106, Firefox 162.0 and VS Code 1.150.0. The three apps used separate text fixtures in Downloads. The [manifest](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/manifest.json) lists UTC file times and SHA-256 hashes. The [S1 evidence](../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/manifest.json) includes the shared stub log and the recovery registry snapshot.

| Caller | S1 keys alone | Keys and path-string window | Keys and raw-folder-PIDL window | After revocation and key removal |
|---|---|---|---|---|
| Direct API | [Folder argument logged][api-open]. [API returned E_ABORT][abort]. Still waiting at 7.5 s: **worker-reported, evidence unavailable**. | [Matching `SelectItem` callback logged for api-reveal.txt][bstr-api] and [API success][reduced]. | Matching `SelectItem` callbacks logged. Pairing the [ILCreateFromPathW stderr][raw-ilcreate-stderr] with [its callback][raw-api] and the [desktop parser stderr][raw-desktop-stderr] with [its callback][desktop-api] is inferred from timing. The default parser [logged a folder argument][raw-miss]. [Stderr has no HRESULT][raw-absolute]. The 4.2 s cutoff: **worker-reported, evidence unavailable**. | [API success][api-restored]. The keys-absent state for this original call is worker-reported. Exact native selection: **worker-reported, evidence unavailable**. |
| Edge Show in folder | [Folder argument logged][edge]. No native selection observed within 2.8 s: **worker-reported, evidence unavailable**. | [Folder argument logged][edge-bstr]. [No matching callback in retained trace][trace]. No native selection within 25 s: **worker-reported, evidence unavailable**. | [Matching `SelectItem` callback logged for edge-reveal.txt][edge-hit]. | Exact native selection: **worker-reported, evidence unavailable**. |
| Firefox Show in Folder | [Folder argument logged][ff]. No native selection observed within 10 s: **worker-reported, evidence unavailable**. | [Folder argument logged][ff-bstr]. [No matching callback in retained trace][trace]. No native selection within 25 s: **worker-reported, evidence unavailable**. | [Matching `SelectItem` callback logged for firefox-reveal.txt][ff-hit]. | Exact native selection: **worker-reported, evidence unavailable**. |
| VS Code Reveal in File Explorer | [Folder argument logged][code]. No native selection observed within 10 s: **worker-reported, evidence unavailable**. | [Folder argument logged][code-bstr]. [No matching callback in retained trace][trace]. No native selection within 25 s: **worker-reported, evidence unavailable**. | [Matching `SelectItem` callback logged for code-reveal.txt][code-hit]. | Exact native selection: **worker-reported, evidence unavailable**. |
| `explorer.exe /select,` | Exact native selection: **worker-reported, evidence unavailable**. | Exact native selection in the isolated repeat at 2 and 4 s: **worker-reported, evidence unavailable**. | Exact native selection: **worker-reported, evidence unavailable**. | [Exact native selection in single-route recovery run](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/cli-selection.png); [input](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/cli-command.png); [UTC timestamps](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/cli-recovery.txt); [Registry64 snapshot](../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/recovery-registry64.json). |

The S1 stub logged file-system folder arguments without attempting a namespace handoff. The timed native observations came from the worker and the old per-route outcomes did not survive. The CLI analysis uses the isolated original result and the separately labeled keys-absent recovery screenshot. The ambiguous batch is excluded.

The combined warm run used two independent HWNDs and cookies for the same Downloads path. The [path-string window logged the matching direct API callback](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/s2-window.log#L54-L58). The [raw-PIDL window logged matching callbacks for all three apps](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/s2-window.log#L59-L70), all with flags `0x1d`. Both final `Revoke` calls [reported success](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/s2-window.log#L71-L74). That log records return values only. See [S1 cleanup](s1-handler-keys.md#cleanup-and-open-checks) for the guest state.

## COM effort

The three explicit interfaces were `IWebBrowserApp`, `IServiceProvider` and `IShellView`. They inherit `IWebBrowser` and `IDispatch` through `IWebBrowserApp`, `IOleWindow` through `IShellView`, and `IUnknown` at the root. The pinned `windows-implement 0.60.2` macro generated vtables, COM identity, `QueryInterface` and reference counting. In the original run its default also exposed `IAgileObject` and `IMarshal`. The STA registered its HWND with `RegisterPending` and `Register`. The API read `HWND` and `Document`, then queried `SID_SFolderView` for `IShellView`. The view logged `SelectItem` with the resolved file path. A path BSTR and a `VT_ARRAY|VT_UI1` buffer from `InitVariantFromBuffer` are **reportedly accepted on this build**. The [registration log](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/s2-window.log#L22-L41) records equal pending and final cookies. [IShellWindows reference](https://learn.microsoft.com/en-us/windows/win32/api/exdisp/nn-exdisp-ishellwindows)

- [SHOpenFolderAndSelectItems returned E_NOINTERFACE](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/api-window.txt) in the worker-reported build without `IWebBrowserApp`. The automation interface lookup is inferred from the configuration and the lack of callbacks. [Registration trace](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/s2-window.log#L1-L3)
- [SHOpenFolderAndSelectItems returned E_FAIL](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/api-window-app.txt) after the logged `HWND` and `Document` getter entries. The `Document` implementation was unsupported in the worker-reported build. [Getter trace](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/s2-window.log#L4-L8)
- [SHOpenFolderAndSelectItems returned E_NOINTERFACE](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/api-window-doc.txt) after the logged `IServiceProvider::QueryService` request for `SID_SFolderView` and `IID_IShellView`. The configuration that declined this request is worker-reported. [Service request](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/s2-window.log#L9-L14)
- [SHOpenFolderAndSelectItems succeeded][reduced] with the worker-reported reduced interface set. The trace records a [matching SelectItem callback][bstr-api].

## PIDL diagnostics and open checks

The BSTR registration matched `SHParseDisplayName` with [a relative item][bstr-api] or [an absolute item](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/api-absolute.txt). The [desktop parser](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/api-desktop.txt) and [ILCreateFromPathW](../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/api-ilcreate.txt) variants both logged the [folder argument](../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L42-L43). Their observation cutoff of 4.5 s is **worker-reported, evidence unavailable**. With the raw registration, both variants returned success in their [ILCreateFromPathW stderr][raw-ilcreate-stderr] and [desktop parser stderr][raw-desktop-stderr] captures. Their pairing with the matching callbacks is inferred from timing. The [absolute SHParseDisplayName diagnostic][raw-absolute] fell back to a folder argument. The diagnostic variants changed both folder and item inputs. The experiment does not isolate which difference caused the match or miss. [Firefox implementation](https://searchfox.org/firefox-main/source/xpcom/io/nsLocalFileWin.cpp) · [Electron implementation](https://github.com/electron/electron/blob/main/shell/common/platform_util_win.cc)

**Harness fixes — fixed, not re-run.** Both executables check the guest firmware UUID before using the shell. The window sets `Agile = false`, attempts to revoke each owned cookie on its STA before destroying the HWND, logs revoke failures and `GetMessageW == -1`, and releases local COM interfaces before `CoUninitialize`. The historical evidence was collected with the original macro default. Repeat cross-process delivery with the non-agile object, independently check failed or interrupted revocation, and cover forced exit in M6.

The S2 window can swallow log-write failures and exit with status 0 after a registration or revoke error. M6 must surface failures through the process exit code and record the thread ID for callbacks so STA delivery can be verified.

Open checks include cold activation, active-tab or folder changes, both identities on one production HWND, multi-selection, other folder types and Windows builds, and **independent revocation verification with the S1 keys still installed**. M6 uninstall and moved-exe recovery also remain unrun. [Harness](../../spikes/s2-show-in-folder/README.md)

[api-open]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L33
[abort]: ../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/api-keys.txt
[bstr-api]: ../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/s2-window.log#L23-L26
[reduced]: ../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/api-reduced.txt
[raw-api]: ../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/s2-window.log#L34-L37
[desktop-api]: ../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/s2-window.log#L38-L41
[raw-miss]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L44
[raw-ilcreate-stderr]: ../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/raw-ilcreate.txt
[raw-desktop-stderr]: ../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/raw-desktop.txt
[raw-absolute]: ../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/raw-absolute.txt
[api-restored]: ../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/api-restored.txt
[edge]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L32
[ff]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L34
[code]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L35
[edge-bstr]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L39
[ff-bstr]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L40
[code-bstr]: ../../spikes/s1-handler-keys/evidence/M0-S1S2-20261214/s1-launch.log#L41
[trace]: ../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/s2-window.log#L22-L30
[edge-hit]: ../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/s2-window.log#L42-L45
[ff-hit]: ../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/s2-window.log#L46-L49
[code-hit]: ../../spikes/s2-show-in-folder/evidence/M0-S1S2-20261214/s2-window.log#L50-L53
