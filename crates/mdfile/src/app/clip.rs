//! Cut, copy and "copy path" of the selected rows. The clipboard itself, and every path that
//! goes on it, belong to its worker (`mdfile_win::clipboard`); this decides what is asked for
//! and which rows are drawn as cut.
//!
//! Pasting needs the operation queue. Until that is here, nothing asks for `Event::Read`:
//! the queue starts with `clipboard.read`, takes the `Offer`, and calls `finish` when every
//! step of the move is done.

use super::*;
use mdfile_core::clipboard::{Clip, Effect, name_text, path_text};
use mdfile_win::clipboard::{Clipboard, Event as Answer};

/// How long a closing window waits for its last copy. Longer than the worker tries to open
/// a clipboard that another program holds.
pub(super) const CLOSE_WAIT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Take {
    Files(Effect),
    Paths,
    Names,
}

pub(super) struct Files {
    pub(super) clipboard: Clipboard,
    pub(super) clip: Clip,
}

impl Files {
    pub(super) fn new(live: bool) -> Self {
        Self {
            clipboard: if live {
                Clipboard::system()
            } else {
                Clipboard::default()
            },
            clip: Clip::default(),
        }
    }
}

/// The keys of PLAN §3.5. Ctrl+V waits for the queue.
pub(super) fn take_key(event: &Event) -> Option<Take> {
    let Event::Key(k) = event else { return None };
    let Some(KeyName::Char(c)) = &k.name else {
        return None;
    };
    if !k.mods.ctrl || k.mods.alt || k.mods.control {
        return None;
    }
    match (c.to_ascii_lowercase(), k.mods.shift) {
        ('c', false) => Some(Take::Files(Effect::Copy)),
        ('x', false) => Some(Take::Files(Effect::Move)),
        ('c', true) => Some(Take::Paths),
        _ => None,
    }
}

impl MdfileApp {
    pub(super) fn selection_ready(&self) -> Result<(), &'static str> {
        self.rows_ready()?;
        if self.details.selection().is_empty() {
            Err("nothing selected")
        } else {
            Ok(())
        }
    }

    /// Only while the rows have the focus: a text field keeps its own Ctrl+C.
    pub(super) fn take_key(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        let Some(take) = take_key(event) else {
            return false;
        };
        if !matches!(self.region(), Region::Rows | Region::Header)
            || !cx.focused()
            || !self.address.permits_shortcut(event)
            || self.details.composing()
        {
            return false;
        }
        if matches!(event, Event::Key(k) if k.repeat)
            || self.details.captured()
            || self.pages.captured()
            || self.pressed.held().is_some()
            || self.details.selection().is_empty()
        {
            return true;
        }
        // Say so: what was copied before is still there, and would be pasted instead.
        match self.selection_ready() {
            Ok(()) => self.take_selection(cx, take),
            Err(reason) => self.clip_error(cx, take, &reason),
        }
        true
    }

    pub(super) fn take_selection(&mut self, cx: &mut impl InputHost, take: Take) {
        let Some(paths) = self
            .pane
            .as_ref()
            .and_then(|pane| self.details.selected_paths(pane))
        else {
            return;
        };
        let send = cx.sender();
        let wake = move || send(Msg::Clipboard);
        let clipboard = &mut self.clip.clipboard;
        let asked = match take {
            Take::Files(effect) => clipboard.put_files(effect, paths, wake),
            Take::Paths => clipboard.put_text(move || path_text(&paths()), wake),
            Take::Names => clipboard.put_text(move || name_text(&paths()), wake),
        };
        if let Err(error) = asked {
            self.clip_error(cx, take, &error);
        }
    }

    fn clip_error(&mut self, cx: &mut impl InputHost, take: Take, reason: &dyn std::fmt::Display) {
        let what = if take == Take::Files(Effect::Move) {
            "cut"
        } else {
            "copy"
        };
        self.file_error(
            cx,
            std::io::Error::other(format!("Could not {what}: {reason}")),
        );
    }

    pub(super) fn poll_clipboard(&mut self, cx: &mut impl InputHost) {
        let mut changed = false;
        while let Some(answer) = self.clip.clipboard.poll() {
            match answer {
                Answer::Wrote { effect, marks } => changed |= self.clip.clip.wrote(effect, marks),
                Answer::Lost => changed |= self.clip.clip.lost(),
                Answer::Failed { effect, error } => {
                    let take = effect.map_or(Take::Paths, Take::Files);
                    self.clip_error(cx, take, &error);
                }
                Answer::WroteText | Answer::Read(_) => {}
            }
        }
        if changed {
            cx.request_redraw_all();
        }
    }
}
