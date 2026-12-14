# Spike S3: OLE drag and drop inside the toolkit’s loop

Each run creates three folders under a fresh temporary root. The incoming folder
contains `in-echo.txt` and `in-foxtrot.txt`. The source folder holds the spike’s three
outgoing pairs, and the destination starts empty. Interactive runs open the
incoming and destination folders in Explorer. Outgoing drags offer Copy only by
default. Incoming drops are logged and perform no file operation.

The spike refuses an outgoing pair if either destination name exists before the
drag or at release. It verifies both originals after the drag. When matching
copies are visible in the dedicated destination, the spike logs that path. It
checks for up to two seconds without blocking the spike window. The runner also
checks for late copies when the spike closes. Native move experiments
require the explicit `--allow-move` option, which the checklist does not use.

[Windows results](../../docs/spikes/s3-ole.md) ·
[Five acceptance conditions](../../docs/spikes/s3-drag-out.md#4-what-the-windows-run-decides)

## Build and run from the repository root

~~~powershell
cargo test --manifest-path spikes/s3-ole/Cargo.toml --locked
cargo build --release --manifest-path spikes/s3-ole/Cargo.toml --locked
~~~

If the ignored `toolkit-patched` checkout is missing, prepare it before building
the patched release.

~~~powershell
git clone --no-checkout https://github.com/Kaan88/markdown-shared-rs spikes/s3-ole/toolkit-patched
git -C spikes/s3-ole/toolkit-patched checkout --detach 745a07306ab5717c1e06f831bb4e309eddabc6df
git -C spikes/s3-ole/toolkit-patched apply --check ../host-patch/run-modal.patch
git -C spikes/s3-ole/toolkit-patched apply ../host-patch/run-modal.patch
cargo build --release --manifest-path spikes/s3-ole/patched/Cargo.toml --locked
~~~

Build the patched release with the last command above if the checkout is already in place.

### Guided owner run

~~~powershell
pwsh -NoProfile -File .\spikes\s3-ole\owner-run.ps1
~~~

The runner launches deferred, inline, and patched in order, then repeats patched
with worker ticks off. It prints the steps and both Explorer paths, waits for
the spike process to exit, and prints the five verdicts with reasons. A crash is
reported with its exit code and the runner moves on to the next launch.
A Windows session allows one runner and one spike process at a time.
The timestamped logs and fixture folders stay in your temp folder. The runner
lists each run’s folder paths at the end and in its log. You can delete the
listed fixture folders by hand. The spike owns the log file, including panic
messages, locations and backtraces. The runner reads that file as it grows.

Add `-DryRun` for a startup-only check. It verifies both source fixture sets and
the empty destination, closes each spike after two seconds, leaves the Explorer
windows unopened, and reports the drag conditions as inconclusive.

To recheck just the patched launches, including the one with ticks disabled, run
this from the repository root.

~~~powershell
pwsh -NoProfile -File .\spikes\s3-ole\owner-run.ps1 -Only 'Patched,Patched-no-ticks'
~~~

### Individual launches

Each line runs from the repository root in PowerShell. The spike prints the path
to its own timestamped log under `%TEMP%` at startup.

~~~powershell
& .\spikes\s3-ole\target\release\s3-ole.exe
& .\spikes\s3-ole\target\release\s3-ole.exe --inline
$env:MDSHARED_MODAL_TRACE = '1'; & .\spikes\s3-ole\patched\target\release\s3-ole.exe
$env:MDSHARED_MODAL_TRACE = '1'; & .\spikes\s3-ole\patched\target\release\s3-ole.exe --no-ticks
~~~

## Owner’s drag checklist

1. In the Explorer window whose address bar matches `Explorer drag-in directory`,
   select `in-echo.txt` and `in-foxtrot.txt`. Drag them across at least two spike rows,
   try Ctrl and Shift, then drop on a row. Check that the highlight follows and
   the drop log names both files.
2. Grab `alpha.txt` to drag the `alpha.txt` and `bravo.txt` pair. **Drop only into the Explorer window whose address
   bar matches `Explorer destination directory`. Cancel any replace prompt.** Confirm
   `alpha.txt` and `bravo.txt` arrive and the log says both originals are intact. Use
   an unused pair for another Explorer copy in the same run.
3. Grab `charlie.txt` to drag the `charlie.txt` and `delta.txt` pair. Pause a
   second before moving. Drag across at least two
   spike rows, hold still over a row for six seconds, then drop or press Esc. The
   runner uses the logged stationary interval, live ticks, and matching OLE,
   Proxy, and presentation records. Close the spike when finished. In patched
   `--no-ticks`, the queued request and matching frame must both appear before the
   drag returns. If the host skipped the request because a paint was already
   pending, the verdict is inconclusive. Retry after the press repaints.

If either Explorer window closes early, open File Explorer, paste its printed
folder path into the address bar, and press Enter.
