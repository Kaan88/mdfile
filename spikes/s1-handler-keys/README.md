# S1 handler keys harness

> **Spike harness only. The rollback journal has known round-trip flaws (see docs/spikes/s1-handler-keys.md); do not run it outside the disposable VM or reuse it.**

Build from the repository on Windows with the cached dependencies.

```powershell
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --offline --release --manifest-path spikes/s1-handler-keys/Cargo.toml
```

The static MSVC runtime allows the stub to run on the LTSC guest without a
redistributable. Cargo uses its existing build and target directories.

Copy `target/release/s1-handler-keys.exe`, both scripts and `guest-identity.psm1`
into `C:\Users\tester\mdfile-spikes` in the disposable VM. Run `handler.ps1 Inspect`,
`Install` and `Remove` as the guest's tester account. The entry points check
the fixture VM's firmware UUID before acting. The handler uses Registry64 and
keeps a pre-write journal of the baseline and intended writes. Failed installs
and Remove use the same compare-and-restore routine. Keep the journal when a
conflict is reported. The routine leaves conflicting values intact and prunes
recorded empty keys on the three command paths.

`desktop.ps1` is a guest-only STA PowerShell driver. Start it with a hidden
scheduled task set to run only when tester is logged on. Rename a completed
`command.tmp` to `command.ps1` in the fixture directory to issue a command.
The driver atomically publishes console output to `outcome.txt`. Its helper
functions provide keystrokes, mouse clicks and Explorer window and selection
inspection. Creating `stop-desktop-driver` ends the loop.

The stub writes a timestamp, child PID, parent PID and image basename, the
raw Windows command line and the parsed argument list to `s1-launch.log`
beside the executable. It forwards only the two tested namespace targets via
the Explorer desktop browser and keeps a per-target guard for five seconds
after the COM call. If the stub is killed while forwarding, remove its
`*.busy` fixture marker before retrying. Ordinary folder launches are logged
without opening a window.

To test in-place navigation, close every Explorer window, run
`explorer.exe C:\Windows` to open the test's one native window, then invoke
the stub with `--same-window shell:ControlPanelFolder` or
`--same-window shell:RecycleBinFolder`. Reopen the native window for each
case. The probe takes shell window index zero and assumes it is the fixture.

See the [result](../../docs/spikes/s1-handler-keys.md) for the route matrix.
