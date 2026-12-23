# Grid thumbnail controller

`crates/mdfile/src/gridview/thumbnail.rs` holds the controller and
`crates/mdfile/src/app/thumbs.rs` connects it to the live pane. Pictures come
from [the Windows reader](M2-THUMB-READER.md) only. No shell fallback and no
disk cache. Other systems, and app tests that install no source, draw icons.

## How it stays in step with the pane

- There is **one** `Controller`, created after the first frame. It starts no
  thread until a Grid asks for a picture. `thumbnail/workers.rs` starts at
  most two threads on demand and drops without joining; they are reused across
  visits, so retiring a blocked read never creates a replacement worker.
  Submission counts running **and queued** reads, so a second worker starts
  even when an idle first worker has yet to claim a burst. Both take from one
  FIFO. If starting the second thread fails, the existing worker keeps the
  job. Cancellation signals the reader; it cannot interrupt a blocked OS
  operation or a decoder already inside a call. Each whole job, decoding
  included, runs in Windows background mode or its result is discarded.
- `sync_thumbnails` compares the controller with the pane before every paint
  and right after every listing poll that changed something. The pane is the
  authority, so there is no event to miss. The controller serves only a Grid
  whose pane is `Ready` on a folder that is not classified as remote.
- **Another tab, folder or generation:** `open`. Everything is dropped.
- **Another scan of the same folder** (`PaneListing::scan`, which sorting and
  filtering do not change): `refresh`. This is a new epoch. A finished picture
  stays, but its file must
  prove itself again with `recheck` when its cell is next drawn, once per
  scan. A failed proof drops the picture and reads the file afresh. Unfinished
  rechecks are void. A read that is already running goes on under its older,
  stricter scan bound, so a folder that keeps changing cannot restart it for
  ever; its picture is then rechecked like any other. A queued read moves to
  the new scan.
- **A watch report** (`PaneListing::take_touched`): the files it names lose
  their pictures at once, before the rescan it starts. A rescan request, an
  8.3 name (`PHOTOS~1.JPG`) or more than 64 names drops every picture. Other
  names with a `~`, such as Office's temporary files, are ordinary names.
- **No picture:** a file that was refused or did not decode shows its icon. It
  is tried again once per scan and after a report that names it, always behind
  the icon, which only a finished picture replaces. So a OneDrive folder does
  not flicker.
- The scan's bound is `Scan::wall`, the wall clock read as the scan was
  admitted.
- **Leaving:** another view, a page, navigation, a tab switch and closing all
  `retire`. A drive change sets the shared retirement flag, which stops reads
  and hides pictures even before the window is told.
- On wake (`Msg::Thumbnails`), `changed` drains and the pane is redrawn, also
  when a paint of another part of the window drained first. Requests
  use exact `OsString` paths, both optional times, file size, device edge and
  scale bits. The row index is ignored. A result must match its admission by
  `Arc` identity.

Until 2026-12-23 the contract was to discard every picture on each snapshot.
Local panes rescan every 30 s and after every change, so that would have made
the whole Grid blink and reread every visible file each time. Rechecking costs
one folder query per visible file and does not open it.

**What this promises.** A picture is shown only for a file whose row still has
the size and dates it was read with. Once the watch names the file, once a scan
lists other details, or once a recheck fails, the old picture is not painted
again. **What it does not:** if a file is swapped and the watch misses it, the
old picture can stay until the next scan (at most 30 s while the pane is live)
plus the recheck that follows, usually a few frames. Without a working watch
that means until a manual refresh; the rows are then equally old. The reader's
own limits, such as a swapped parent folder, apply as well.

## Bounds at toolkit pin `480d3c9b`

The 24,000,000-byte retained budget is split as follows, in decimal bytes:

| Reservation | Bytes |
| --- | ---: |
| Active native folder capacity | 100,000 |
| Two cancelled reads still holding their keys, at most 101,025 each | 202,050 |
| Bookkeeping allowance | 96,000 |
| Admission counter: live key path capacities plus pixels | 23,601,950 |

These reserves are permanent, even when no worker is blocked. Paths are
bounded in native `OsStr` encoded bytes (100,000 parent + separator +
1,024 leaf); the controller also checks allocation capacity before retention.
Workers and slots share each admitted key by `Arc`. Clearing or cancelling
removes queued and undrained references synchronously. Only active workers
can keep cancelled keys. Five short-path 768² squares fit at 23,592,960
pixel bytes; long paths can reduce that count.

| State | Charge in addition to native path capacity |
| --- | --- |
| Queued, running or undrained read, retries included | Two `4 × edge²` RGBA buffers, reserved before submission |
| Ready | Actual scaled `Image.rgba.capacity()` plus `4 × edge²` for preparation, even before first draw |
| Failed | Zero; shares the 256-slot cap with pending and ready entries |
| Being rechecked | Zero extra; the picture keeps its charge |

At most 16 reads and rechecks together await drain, including completed results. Grid reads
intersecting rows once and marks every matching key before any admission.
`finish_visibility` cancels all unmarked pending work in one queue lock,
even for an empty or zero-area viewport. Off-screen ready images stay cached
until eviction. Only off-screen entries can be evicted, including when the oldest key is
still visible. When full of visible entries, additional cells wait for completions
or show the type icon if nothing is pending. Failed reads and decodes stay
negative until eviction. A new scan retries a refused file, and
rechecks one that did not decode. A retry that does not fit waits.

`Picture` exposes no prepared-capacity getter. This bound relies on Grid's
aspect fit within the requested device square and the pinned `Picture::draw`
rounding its device dimensions, with `gfx::prepare_image` using
`try_reserve_exact(4*w*h)` on an empty vector. Recheck on toolkit changes.
Rechecked 2026-12-23 at pin `480d3c9b`: `picture.rs`, `gfx/painted.rs` (`prepare_image`) and
`mdshared_text::image` are unchanged since `cd17c64e`, so the bound stands. Its JPEG decoder moved to
`zune-jpeg` 0.5.17, which can return a partial picture for damaged data that used to be refused.
Do not draw the borrowed picture into a larger destination. The counter is
not a heap measurement: the 96,000 bytes are an allowance for slot, key and
queue structures, not instrumentation of allocator rounding, closures,
thread stacks or UI objects. Temporary lookup paths and the borrowed
viewport row vector are paint scratch, outside the retained cache.

**Transient work, separate from retention:** per worker, encoded input must
match the listing size and fit 4,000,000 bytes including vector capacity.
The reader must observe that cap during allocation; the controller can only
check the returned buffer. `image::decode` limits each side to 8,192 and
total pixels to 4,000,000 (16,000,000 bytes for one RGBA surface). Conversion
or EXIF rotation can need a second surface. The worker drops encoded input
before scaling, copies even a tiny first frame to avoid retaining a larger
canvas, and checks output capacity against its square (edge ≤ 768). A
cancelled worker can still hold scratch until it returns. Codec internals,
filter tables and painter scratch are not metered by this API. These bounds
exclude most full-size phone and camera photos and do not establish the PLAN 50 MB private
commit target; the 100k live grid measurement is outstanding.

## Verification

With fresh temporary `APPDATA` and `LOCALAPPDATA` and `MDFILE_NO_STATE`,
`MDFILE_SKIP_DISCOVERY`, `MDFILE_SKIP_NET_TESTS` set to `1`:

```text
cargo test --locked --offline -p mdfile --bin mdfile gridview::
```

Coverage includes decoded PNG and JPEG pixels through Grid and the real
Painter at 125%, invalid and oversized data, negative pressure, non-Unicode
names, exact identity through reorder, two blocked workers, epoch changes,
undrained results, scrolling and nonjoining shutdown. Four regressions
failed first on `b80b289`: zero of 15 overlapping admissions survived,
five images were reread instead of one after shifting five prepared 768²
squares, an idle-worker burst stalled, and long parent joins doubled the
cancelled key capacities. Controlled-worker tests also cover scrolling from
16 requests to one unrelated image, clearing the viewport, and injecting
first- and second-worker spawn failures. The Grid suite checks one row read per
intersecting cell on a 100k listing.

Added 2026-12-23, run on Linux with a fake disk: a rescan that keeps an
unchanged picture without rereading, drops a swapped file and one rewritten in
place, and leaves an undecodable one alone; watch reports by name and in full;
refused files; scrolling away from a recheck; drive retirement before the host
wake; and a job that fails to get low priority. `app/navigation_tests/…/thumbs.rs`
runs the same through the real pane, router and painter, checking pixels.
Windows-only tests, passed in CI run 51366250939 on `d8db579`: network and
retired drives, and the production reader from a real file to the Grid and
through a same-stamp swap. After the review of that commit: icons of refused
files that never change, a running read that outlives new scans, and a result
drained by a partial paint.
