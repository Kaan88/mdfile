# Grid thumbnail controller (test-only)

`crates/mdfile/src/gridview/thumbnail.rs` is behind `cfg(test)`. The thirteen
Windows tests use synthetic bytes and an injected reader. There is no app
route, live file reader, shell fallback, disk cache or worker priority change
in this slice.

## Integration contract

- Keep **one** `Controller` for the active grid; the limits are per instance.
  Reuse it across visits so retiring a blocked read never creates replacement
  workers. `thumbnail/workers.rs` starts at most two threads on demand and
  drops without joining. Unlike the pinned pool's idle check, submission
  counts running **and queued** reads, so a second worker starts even when
  an idle first worker has yet to claim a burst. Both take from one FIFO;
  either can drain it if the other blocks. If starting the second thread
  fails, the existing worker keeps the job. Cancellation signals the reader; it cannot interrupt
  a blocked OS operation or a decoder already inside a call.
- `Controller::new` takes an `Arc` reader and a cheap nonblocking wake. The
  reader adapter should forward `(path, size, modified, created, max_bytes,
  cancelled)` to `mdfile_win::thumbnail::read_local` (the last argument is a
  borrowed `Fn() -> bool`). Arrange low priority for the whole worker job,
  including decode, at integration. Do not use F6's path loader.
- Call `activate(folder)` only for a confirmed local listing, with its exact
  native parent, on **every snapshot replacement**, even a same-generation
  refresh with identical metadata. This advances the controller epoch and
  discards cached positives, failures, queued and undrained work. `retire()`
  disables requests and does the same on departure, drive retirement or
  lost eligibility. On individual changes call `invalidate(path)` for every
  affected spelling (both sides of a rename); if uncertain, reset the epoch.
  Process these events before draining or painting. The controller cannot
  discover replacement or locality from rows alone.
- On wake, `poll()` and redraw on change. Use `&mut controller.frame(p.scale)`
  once per `Layout::draw` with the same painter scale. A frame drains too.
  Requests use exact `OsString` paths, both optional times, file size, device
  edge, scale bits and epoch. The row index is ignored. A result must match
  the original admission by `Arc` identity. Grid eligibility and extension
  checks are only filters; the reader must enforce local-only, safe opens,
  metadata validation, cancellation and bounded allocation itself.

## Bounds at toolkit pin `cd17c64e`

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
| Queued, running or undrained | Two `4 × edge²` RGBA buffers, reserved before submission |
| Ready | Actual scaled `Image.rgba.capacity()` plus `4 × edge²` for preparation, even before first draw |
| Failed | Zero; shares the 256-slot cap with pending and ready entries |

At most 16 admissions await drain, including completed results. Grid reads
intersecting rows once and marks every matching key before any admission.
`finish_visibility` cancels all unmarked pending work in one queue lock,
even for an empty or zero-area viewport. Off-screen ready images stay cached
until eviction. Only off-screen entries can be evicted, including when the oldest key is
still visible. When full of visible entries, additional cells wait for completions
or show the type icon if nothing is pending. Failed reads and decodes stay
negative until eviction, invalidation or epoch change.

`Picture` exposes no prepared-capacity getter. This bound relies on Grid's
aspect fit within the requested device square and the pinned `Picture::draw`
rounding its device dimensions, with `gfx::prepare_image` using
`try_reserve_exact(4*w*h)` on an empty vector. Recheck on toolkit changes.
Rechecked 2026-12-23 at pin `480d3c9b`: `picture.rs`, `gfx/painted.rs` (`prepare_image`) and
`mdshared_text::image` are unchanged since `c8e3eaee`, so the bound stands. Its JPEG decoder moved to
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
exclude many full-size photos and do not establish the PLAN 50 MB private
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
