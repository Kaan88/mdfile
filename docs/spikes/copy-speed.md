# Copy speed: Explorer's engine, CopyFile2, rustyfiles, robocopy and FastCopy

Run on 2026-12-20 on the owner's PC: Windows 11 26H2 (build 26300), Intel i7-14700KF,
C: Samsung 980 PRO NVMe, D: a second NVMe drive, Defender real-time protection off. Other
builds shared the PC (CPU 28% on average; 21 of 199 five-second samples above 50%), so each
figure is the median of three or five rounds, with the order rotated each round. The harness
is in [spikes/copy-speed](../../spikes/copy-speed/README.md); raw output in
[results-20261220.txt](../../spikes/copy-speed/results-20261220.txt).

Times run from start to the call's return, so data may still sit in Windows' write cache.
FastCopy writes most data past the cache, so its figures for larger files are not directly
comparable; small files are less affected.

| Median time | Explorer's engine | rustyfiles | `CopyFile2` ×1 | `CopyFile2` ×16 | Temp name ×16 | robocopy /MT:16 | FastCopy |
|---|---|---|---|---|---|---|---|
| 10,000 × 4 KB in 100 folders, C: → C: | 26.9 s | 1.75 s | 2.76 s | **1.01 s** | 2.17 s | 1.42 s | 1.63 s |
| Same, one folder, C: → C: | 21.9 s | 1.25 s | 2.38 s | **1.11 s** | 3.97 s | 1.54 s | 1.62 s |
| 10,000 × 4 KB, C: → D: | 20.7 s | 0.83 s | 2.25 s | **0.81 s** | 1.38 s | 1.82 s | 1.61 s |
| 2,000 mixed files, 1 GB, C: → D: | 5.7 s | 0.37 s | 0.83 s | **0.29 s** | 0.82 s | 0.54 s | 1.52 s |
| 2 × 1 GB, C: → D: | 0.83 s | 1.08 s | 1.35 s | **0.58 s** | 0.58 s | 1.08 s | 1.54 s |

Peak private memory per copying process was 2–14 MB.

## What it shows

- **Explorer's engine is about 20 times slower with many small files.** Copying the same
  folder through Explorer's scripting interface (`Shell.Application.CopyHere`) took 27.6 s, so
  the harness is not the cause. `windows.storage.dll` imports `CopyFile2`, so the bytes most
  likely go through the same function; the cost is per item. With large files it keeps up.
- **rustyfiles' speed is parallel `CopyFile2`.** Its engine calls `CopyFile2` on up to 16 files
  at once. Plain `CopyFile2` ×16 matched or beat it in every case, so none of its code is needed.
- **`CopyFile2` ×16 beat robocopy and FastCopy** in every case measured here.
- **The "temp name" column is temporary names and the journal together.** It was 2–3.6× slower
  on small files, most in one folder, but the harness turned both on at once, so the cost cannot
  be put on the rename alone, and the chosen design (real names with the journal) was not
  measured. Correction from the review of 2026-12-20; PLAN §5.4 "Measuring" lists the runs still
  needed. The owner chose real names for new files and the temporary name only for replacing.
- **Harness shortcuts** (fine for a first look, not for a production claim): the copy callback
  only counts; the temp-name variant records a completion line even when a copy fails and turns
  names into lossy strings; timed rounds check counts and sizes, only the warm-up checks content;
  the source is read first, so the cache is warm; external programs include their process start.

## Not measured

Time until the data is on disk, a cold cache, HDD, USB and network destinations, Defender
real-time protection on, pause and cancel, and the Recycle Bin (it would have touched the
owner's own bin).
