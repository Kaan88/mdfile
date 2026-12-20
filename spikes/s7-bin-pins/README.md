# S7 — Recycle Bin and Quick access

A Windows-only spike for direct $I/$R writing and comparison with
IFileOperation. Results and exceptions are in
[the S7 result page](../../docs/spikes/s7-bin-pins.md).

## Source

Sprawl commit **ca0a33f8a9a8c29ec60eafc5af659a3b96a73ed6** in the local
reference clone.

| Upstream file | Code used |
|---|---|
| crates/sprawl-advisor/src/recycle.rs | Copied bin lookup, settings, occupancy, pair names and version 2 encoding. The unit tests use synthetic records and paths. The historical integration matrix exercised occupancy on the actual bin. |
| crates/sprawl-advisor/src/clean.rs | Excerpted record-first write, flush, source-handle rename and rollback. The harness computes fixture sizes and returns the pair names directly. The rollback uses the modern disposition call on the just-created record. |
| crates/sprawl-advisor/src/reg.rs | Copied the read-only registry wrapper. |
| crates/sprawl-core/src/local.rs and src/lib.rs | Excerpted local path validation, directory pinning, bounded record open and canonical paths. |

The spike exercises the writer and Windows APIs directly. It has no toolkit
or UI dependency. It does not build the reference clone.

## Build and offline tests

    cargo build --release
    cargo test

## Future integration run on a disposable profile

The revised harness has only been built and unit-tested. A future integration
run needs separate authorization, exclusive use of a disposable Windows
profile and disposable test volumes, and PowerShell 7. The volume inventory
assumes the letter layout from the original spike. Create the baseline
before creating fixtures. The harness expects fresh %TEMP%\s7-spike and
D:\s7-spike roots and enabled NTFS bins with headroom.

    $before = Join-Path $env:TEMP 's7-before.json'
    $after = Join-Path $env:TEMP 's7-after.json'
    $log = Join-Path $env:TEMP 's7-run.jsonl'
    $exe = '.\target\release\s7-bin-pins.exe'
    .\snapshot.ps1 -Phase Before -Output $before
    .\run.ps1 -Mode Settings -Exe $exe -Before $before -Log $log
    .\run.ps1 -Mode Smoke -Exe $exe -Before $before -Log $log -DisposableProfile
    .\run.ps1 -Mode Matrix -Exe $exe -Before $before -Log $log -DisposableProfile
    .\run.ps1 -Mode Pins -Exe $exe -Before $before -Log $log -DisposableProfile
    .\snapshot.ps1 -Phase After -Output $after -ReceiptLog $log
    $start = Get-Content -Raw -LiteralPath $before | ConvertFrom-Json
    $end = Get-Content -Raw -LiteralPath $after | ConvertFrom-Json
    Compare-Object $start $end -Property Name,Count,SHA256,State

Both snapshot endpoints use ordered, individually classified pins in each
shell view. The classifier uses the English Explorer unpin label. The read-only
DestList count cross-checks the classification. A discrepancy or timeout
leaves the comparison unavailable. Each action runs in a child with a
15-second timeout. A matching child receipt, a fresh random fixture and an
observed membership change under the exclusive-profile prerequisite are
required before cleanup can unpin. After an uncertain action the harness
reads membership again, preserves the fixture and stops without a retry.

The writer or the shell's PostDeleteItem callback must return the actual
pair and record bytes. The harness compares the original path, size,
deletion FILETIME, payload manifest and file identity before restore and
checks the destination before orphan cleanup. Endpoint snapshots include
each record's metadata and a digest of its original path. They hash payloads
only when backed by a validated receipt. Keep the logs local. A missing
receipt or uncertain restore preserves the fixture and diagnostic evidence
for review. Durable restart recovery is still open.
