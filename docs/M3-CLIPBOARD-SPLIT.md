# M3 task 8: clipboard files and the split

Built as far as it goes without the operation queue (task 6). Paste, "Copy to" and "Move to other
pane" have no key, button or palette row yet. What they need is ready below.

## Clipboard files

| Where | What |
|---|---|
| `mdfile-core/src/clipboard.rs` | `Clip` and `Marks` (which rows are drawn as cut), `Offer` (what a paste would bring), `Pasted`, `ToOtherPane`, and the text of "Copy path" and "Copy name" |
| `mdfile-win/src/clipboard/hdrop.rs` | The bytes of `CF_HDROP` and `Preferred DropEffect`. Pure, tested on every platform |
| `mdfile-win/src/clipboard.rs` | The worker, its requests and events, and the `Backend` it drives |
| `mdfile-win/src/clipboard/system.rs` | The real clipboard |
| `mdfile/src/app/clip.rs` | Ctrl+C, Ctrl+X, Ctrl+Shift+C, the four palette commands, and the marks |

**Threads.** The first copy starts one worker. Nothing runs before that, and nothing here waits on
the window's thread, not even spelling out the selected paths. A clipboard that another program
holds is tried 25 times, 20 ms apart. Then the status bar says that nothing was cut or copied.
A closing window waits up to a second for its last copy to arrive.

**Writing.** The files go out with their effect (2 for a cut, 5 for a copy, as Explorer does) and a
private mark. The mark is how the worker knows that the clipboard is still ours when Windows says
that it changed. When it is not, the cut rows go back to full strength. If another program keeps the
clipboard too busy to look, the worker looks again every second. Our own "Copy path" ends a
cut too. A list that Windows refuses half way is taken off again, so a cut can never arrive as
something else. A name that ends in a dot or a space is refused: other programs would act on a
different file.

**Reading.** The list comes from another program, so offsets, lengths and counts are checked
(128 MB, about a million paths, 32,767 units each). A path must be a full path to something inside a
drive or a share. Devices, streams, wildcards, `..` and whole drives are refused, and one bad path
refuses the whole list. Only a plain "move" counts as a cut. The files and their effect are read
together: if the clipboard changed in between, both are read again.

**For the queue (task 6).** Call `clipboard.read(wake)`. The answer is `Event::Read` with an
`Offer { paths, effect, ticket }`, which `poll_clipboard` in `app/clip.rs` drops today. When every
step of a move has finished, call `finish(ticket, Pasted::All)`. If anything stayed behind, call it
with `Pasted::Part`. Only `All` is told to the program that cut the files: performed "none",
logically "move", paste succeeded "move", the way Microsoft describes a move that the target did
itself. That way Explorer never deletes a source, and the cut is taken off the clipboard.

## Split

`mdfile/src/app/split.rs`, with the panes of a tab in `mdfile-core/src/state/tabs.rs`.

The pane with the focus uses the same fields as the only pane of an ordinary tab. The other one
waits in a `Side`. Work for it (`on_other`) makes the two change places for one call, so every rule
about listings, trees, thumbnails, history and bookmarks holds for both without a second copy. While
they have changed places, `away()` is true: the pane has timers with names of its own (`lane`) and
cannot reach the address bar, the sidebar, composition, the status bar or the palette. New code that
belongs to a pane has to go through `lane` for a timer, and new state of a pane has to be added to
`Side` and `swap_sides`.

**What floats over the panes.** The menus of the tabs, Back's list and the palette take their events
before the split sees them. The address bar comes after it, so `under_address` asks first: whatever
is on its suggestions, its message or its menus goes there, and nothing below is hovered, scrolled or
pressed. New things that float over a pane need the same.

**Open folders in Tree.** The window remembers them for all its tabs (`Live.open`). While a tab is
split each pane has a copy, because both can show the same folder with different ones open. When the
tab hides or the split ends, the window learns what the panes showed, the focused one last, and each
pane of a hidden split tab gets its own back.

- Ctrl+Shift+S and the Split button divide the tab and end the split. ✕ closes its own pane. The
  new pane takes the focus, and shows the folder it last had in this tab.
- A click gives a pane the focus and does what a click does. The wheel scrolls the pane under the
  pointer without that. Tab and F6 go through the panes from left to right.
- A press that closes the address editor or leaves the sidebar means the same in either pane: it
  selects, and is never half of a double click. Text still being composed is dropped with the focus.
- The divider drags until the button, a key or a lost window lets it go. A double click makes it
  even, and Alt+Shift+Left and Right move it by 5%. Neither pane gets narrower than 180 px.
- Column widths and hidden items stay settings of the window and reach both panes. Two panes share
  the 24 MB of one pane's thumbnails.
- A tab keeps both panes when it is hidden, duplicated, closed and reopened. A session with a split
  tab is written as `[mdfile-v3]`. Every other session is still written as before, and v1 and v2
  still load. **A build from before the split cannot read v3**, and shows no notice: it says "session
  disabled" on stderr only, starts without the saved tabs and window place, and saves nothing in that
  run. The file stays as it was, so the newer build finds its tabs again.
- Each pane is a group for a screen reader, with its folders and its close button. The divider is a
  splitter that can be moved from there.

**For the queue.** `to_other_pane(effect)` gives a `ToOtherPane { effect, sources, to }`, or the
reason why there is nothing to send. Run the result on a worker, since it spells out the paths.

## Differences from PLAN and mockup 08

- The bar has no "Copy to" and "Move" buttons, and Paste is not in the palette, until the queue.
- Both panes show all four columns and scroll sideways at 1280 px. The mockup leaves out Type.
- A strip that is too narrow starts with "…". The mockup shows the last two folders.
- The keys for the divider are not in PLAN §3.5.
- The status bar shows only the pane with the focus.
- "Copy path" writes each path in quotes, one to a line, like Explorer.
- With both panes in Tree view on the same share, each may read one folder at a time, so the share
  can be asked for two at once.

## What only Windows can show

Nothing here has touched a real Windows clipboard yet. `the_real_clipboard_carries_files_both_ways`
does, when `MDFILE_TEST_CLIPBOARD` is set. CI sets it. Leave it unset on a PC in use, because it
replaces what was copied. By hand:

1. Copy and cut in mdfile, paste in Explorer, on one drive and across two. After the cut the rows
   are at full strength and the files are gone here.
2. Cut in mdfile, then copy text in another program: the rows come back.
3. Copy while a clipboard manager is running, and with the Windows clipboard history on.
4. Close mdfile right after Ctrl+C, then paste in Explorer.
5. Compose with an IME in one pane and click the other: nothing of it arrives there.
6. Split with a mouse at 125% and 150%, and with Narrator.

`MDFILE_SPLIT_RENDERS=<folder>` keeps the six pictures of `the_split_window_looks_like_the_mockup`.
