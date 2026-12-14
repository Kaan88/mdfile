# S2 show in folder harness

Build the two guest executables with the cached dependencies and the existing
Cargo directory settings.

```powershell
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --offline --release --manifest-path spikes/s2-show-in-folder/Cargo.toml
```

Copy `target/release/s2-select.exe` and `target/release/s2-window.exe` from this
spike directory to the tester's fixture directory in the disposable VM. Use
an interactive tester session for both.

1. Put separate text fixtures in the tester's Downloads folder. Create a
   local HTML page whose download links use a text Blob and a `download`
   filename. Use the page to create a download entry in each browser.
2. Apply the [S1 keys](../s1-handler-keys/README.md) and close ordinary Explorer
   windows before each caller. Run `s2-select.exe <folder> <full-file-path>`.
   Also trigger Edge's Show in folder, Firefox's Show in Folder, VS Code's
   Reveal in File Explorer, and `explorer.exe /select,<full-file-path>`.
   Check the S1 stub and Explorer's selected items after each caller.
3. Run `s2-window.exe <folder>` before repeating the same callers. This
   registers a path string. Close the probe, then repeat with
   `s2-window.exe <folder> ilcreate` to register the raw filesystem PIDL.
   The window writes `s2-window.log` beside the exe. A selection is confirmed
   by a logged callback with the expected full path. Close the window, or
   send `WM_CLOSE` to its logged HWND, to revoke its cookie.
4. The direct caller accepts `absolute`, `desktop`, or `ilcreate` as a
   third argument to use an absolute item PIDL. The last two also change the
   parser. Use a trailing separator on the folder argument for the desktop
   parser diagnostic. Remove the S1 keys after closing the test window.

Both executables check the fixture VM firmware UUID before calling the
shell. The revised window handles close by leaving its STA message loop,
revoking its cookies, then destroying the HWND. These harness changes were
built and linted and have yet to be exercised in the VM.

The registered HWND is a callback probe with a Win32 message loop. It has no
item renderer. The [result](../../docs/spikes/s2-show-in-folder.md) describes
the interfaces and the observed selection routes.
