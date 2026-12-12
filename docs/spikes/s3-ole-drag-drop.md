# S3 OLE drag and drop: reading notes before the Windows run

**Status:** not run. These notes come from reading the toolkit's host at the pin `745a073`
(2026-12-12), so the Windows run can start from what the host lacks. Citations are under
`crates/mdshared-ui/src/`.

- **winit's own drop target can't be turned off through the host today.** Nothing in the crates
  calls `with_drag_and_drop`; `Config` (`host.rs:550-567`) has no such option and no hook for raw
  window attributes. A `Config` switch is about a day of toolkit work. Turning it off also ends the
  host's `FileHovered` / `FileDropped` events (`host/run.rs:1404-1424`, `host/file_drop.rs`), so
  mdfile's own `IDropTarget` replaces them.
- **No frame can be drawn during the drag.** A frame is drawn only by the private `Host::frame`
  (`host/run.rs:937-1080`, presenting through `draw_place_present` at `411-430`), called on
  `RedrawRequested` and at reveal. `DoDragDrop` would be called from inside `App::event`, where the
  host already holds the app, window, animator and fonts, and `Cx` has no access to the bitmap or
  surface. While the modal loop runs, winit's events queue up, so the row under the pointer can't
  be highlighted.
- **What the host would expose** (either): a host-owned `Cx::drag(data, effects, feedback)` that
  runs `DoDragDrop`, implements `IDropSource`, and draws a frame from its callbacks; or a lower
  `Cx::paint_now(...)`, which means taking `frame()` out of `Host`. Timers and animations stop
  during the modal loop either way; a Win32 timer or the regular `DragOver` calls would drive them
  (inferred, not read).

The run itself (both directions with Explorer, repaint during the drag) needs Windows.
