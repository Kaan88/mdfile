//! Per-pane travel. Only completed visits occupy history slots. Keep the
//! outgoing bookmark in its slot until the requested scan actually commits.
use crate::{
    details::{Bookmark, Details},
    skin::Skin,
};
use mdfile_core::{
    address::{NoEnv, parse_address},
    completion::{Destination, FileTarget},
    listing::{Generation, PanePhase, real::RealPaneListing},
    location::FolderPath,
};
use mdshared_ui::{
    gfx::{Painter, mix},
    glyph,
    host::{Button, Event},
    keys::{KeyName, Mods},
    menu::{Item, Menu},
    theme::Palette,
};
use std::path::Path;

const LIMIT: usize = 64;

pub fn start_folder(path: &Path) -> Option<FolderPath> {
    // Lexical only. In particular never canonicalize a network argument.
    let absolute = std::path::absolute(path).ok()?;
    // An OS argument is already delimited. Protect literal '%' and trailing
    // whitespace from the address parser, just like the session codec.
    let quoted = format!("\"{}\"", absolute.to_str()?.replace('%', "%%"));
    parse_address(&quoted, None, &NoEnv)
        .ok()?
        .as_folder()
        .cloned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Back,
    Forward,
    Up,
    Refresh,
}
#[cfg(feature = "a11y")]
impl Control {
    pub fn label(self) -> &'static str {
        ["Back", "Forward", "Up", "Refresh"][self as usize]
    }
}
pub const CONTROLS: [Control; 4] = [
    Control::Back,
    Control::Forward,
    Control::Up,
    Control::Refresh,
];

pub fn shortcut(event: &Event) -> Option<Control> {
    use Control::*;
    match event {
        Event::Press {
            button: Button::Back,
            ..
        } => Some(Back),
        Event::Press {
            button: Button::Forward,
            ..
        } => Some(Forward),
        Event::Key(k) if !k.repeat && k.mods.none() && k.name == Some(KeyName::Backspace) => {
            Some(Back)
        }
        Event::Key(k)
            if !k.repeat
                && k.mods
                    == (Mods {
                        alt: true,
                        ..Default::default()
                    }) =>
        {
            match k.name {
                Some(KeyName::Left) => Some(Back),
                Some(KeyName::Right) => Some(Forward),
                Some(KeyName::Up) => Some(Up),
                _ => None,
            }
        }
        _ => None,
    }
}

struct Visit {
    retired: bool,
    id: u64,
    folder: FolderPath,
    bookmark: Option<Bookmark>,
    /// The folder showed hidden items on this visit. A change of the window's setting clears
    /// it, so while that is off this is always a visit to a hidden item.
    hidden: bool,
}
struct Pending {
    streamed: Option<Bookmark>,
    failed: bool,
    retrying: bool,
    generation: Generation,
    input_revision: u64,
    index: Option<usize>,
    folder: FolderPath,
}
#[derive(Default)]
pub struct History {
    // Set only for the synchronous restart of a suspended scan. Its visibility
    // must be known before begin_navigation requests the incoming view.
    resuming: Option<Bookmark>,
    last_id: u64,
    visits: Vec<Visit>,
    current: Option<usize>,
    pending: Option<Pending>,
}

impl History {
    // Reader generations restart after tab eviction. Visit IDs survive it.
    // Another scan can commit, truncate forward history or evict the front
    // between a shortcut arriving and the previous bookmark finishing.
    pub fn visit_id(&self, index: usize) -> u64 {
        self.visits[index].id
    }
    pub fn index_of(&self, id: u64) -> Option<usize> {
        self.visits.iter().position(|visit| visit.id == id)
    }
    pub fn origin(&self) -> Option<usize> {
        self.current.filter(|&i| !self.visits[i].retired)
    }

    // Keep paths for explicit travel, never their old view state or rollback rights.
    pub fn retire(&mut self, changed: &impl Fn(&FolderPath) -> bool) -> bool {
        let mut affected = false;
        if let Some(request) = &mut self.pending
            && changed(&request.folder)
        {
            request.streamed = None;
        }
        for visit in &mut self.visits {
            if changed(&visit.folder) {
                affected = true;
                visit.bookmark = None;
                visit.hidden = false;
                visit.retired = true;
            }
        }
        affected
    }

    pub fn replaced_target(&mut self, pane: &RealPaneListing, input_revision: u64) {
        // Rebind only the path. A restart of a committed visit reuses its slot.
        let Some(folder) = pane.target_location().and_then(|l| l.as_folder()) else {
            return;
        };
        let index = self.target_index(folder);
        self.request(pane, index, folder.clone(), input_revision);
    }

    // A pending new visit has no slot, even when it failed. Its origin
    // remains a separate Back destination after retirement and F5.
    pub fn target_index(&self, folder: &FolderPath) -> Option<usize> {
        if let Some(pending) = &self.pending {
            return pending.index.filter(|&i| self.visits[i].folder == *folder);
        }
        self.current.filter(|&i| self.visits[i].folder == *folder)
    }

    fn adjacent(&self, forward: bool) -> Option<usize> {
        let current = self.current?;
        let at = match &self.pending {
            // A retired current visit still occupies its slot. Its failed
            // reopen is not a new visit from which Back should return here.
            Some(pending)
                if self.visits[current].retired
                    && pending.index.map_or_else(
                        || pending.folder == self.visits[current].folder,
                        |i| i == current,
                    ) =>
            {
                current
            }
            Some(Pending { failed: true, .. }) => return (!forward).then_some(current),
            Some(Pending { index: None, .. }) => return (!forward).then_some(current),
            Some(Pending {
                index: Some(index), ..
            }) => *index,
            None => current,
        };
        if forward {
            (at + 1 < self.visits.len()).then_some(at + 1)
        } else {
            at.checked_sub(1)
        }
    }
    pub fn enabled(&self, control: Control, base: &FolderPath) -> bool {
        match control {
            Control::Back => self.adjacent(false).is_some(),
            Control::Forward => self.adjacent(true).is_some(),
            Control::Up => !base.is_root(),
            Control::Refresh => true,
        }
    }
    pub fn menu(&self, skin: Skin) -> Option<Menu<u64>> {
        let last = self.adjacent(false)?;
        let items = (0..=last)
            .rev()
            .map(|i| {
                Item::new(self.visit_id(i), self.visits[i].folder.to_path_string())
                    .icon(glyph::FOLDER)
            })
            .collect();
        let r = skin.nav_rect(0);
        Some(Menu::new(items, r.x, r.bottom() + 4., false).with_look(skin.address_menu()))
    }
    pub fn destination(&self, index: usize) -> Destination {
        Destination {
            folder: self.visits[index].folder.clone(),
            select: None,
        }
    }
    pub fn travel(
        &self,
        control: Control,
        base: &FolderPath,
    ) -> Option<(Destination, Option<usize>)> {
        match control {
            Control::Back | Control::Forward => {
                let i = self.adjacent(control == Control::Forward)?;
                Some((self.destination(i), Some(i)))
            }
            Control::Up => Some((
                Destination {
                    folder: base.parent()?,
                    select: Some(FileTarget {
                        name: base.leaf_name()?.to_owned(),
                        hidden: self
                            .current
                            .and_then(|i| i.checked_sub(1))
                            .and_then(|i| self.visits.get(i))
                            .is_some_and(|v| v.hidden && Some(&v.folder) == base.parent().as_ref()),
                    }),
                },
                None,
            )),
            Control::Refresh => None,
        }
    }

    pub fn depart(&mut self, pane: &RealPaneListing, details: &mut Details) {
        if self.pending.is_none()
            && let Some(i) = self.origin()
            && matches!(
                pane.phase(),
                PanePhase::Ready { .. } | PanePhase::Disconnected { .. }
            )
        {
            self.visits[i].bookmark = details.depart(pane);
        }
    }
    /// After the user turned hidden items on or off for the window, no visit keeps its own.
    pub fn forget_hidden(&mut self, show: bool) {
        let streamed = self.pending.as_mut().and_then(|p| p.streamed.as_mut());
        for saved in self.resuming.iter_mut().chain(streamed) {
            saved.show_hidden = show;
        }
        for visit in &mut self.visits {
            visit.hidden = false;
        }
    }
    /// The current visit now shows hidden items, to reach one of them.
    pub fn reveal(&mut self) {
        if let Some(i) = self.origin() {
            self.visits[i].hidden = true;
        }
    }
    /// Whether `pane` is at the current visit and that one shows hidden items.
    pub fn reveals(&self, pane: &RealPaneListing) -> bool {
        self.origin().is_some_and(|i| {
            let visit = &self.visits[i];
            visit.hidden
                && pane.target_location().and_then(|l| l.as_folder()) == Some(&visit.folder)
        })
    }
    pub fn hidden(&self, index: Option<usize>) -> bool {
        self.resuming.as_ref().map_or_else(
            || index.is_some_and(|i| self.visits[i].hidden),
            |saved| saved.show_hidden,
        )
    }
    pub fn request(
        &mut self,
        pane: &RealPaneListing,
        index: Option<usize>,
        folder: FolderPath,
        input_revision: u64,
    ) {
        self.pending = Some(Pending {
            streamed: self.resuming.take(),
            retrying: false,
            generation: pane.generation(),
            input_revision,
            index,
            folder,
            failed: matches!(pane.phase(), PanePhase::Failed(_)),
        });
    }
    pub fn retry(&mut self, pane: &RealPaneListing, input_revision: u64) {
        if let Some(pending) = &mut self.pending
            && pending.failed
            && pane.phase().is_loading()
            && pane.target_location().and_then(|l| l.as_folder()) == Some(&pending.folder)
        {
            pending.generation = pane.generation();
            // Retry belongs to the original intent. A newer row choice may
            // have been lost with the failed scan; it still vetoes the older
            // explicit target, history entry and tab bookmark at commit.
            if pending.input_revision != input_revision {
                pending.streamed = None;
            }
            pending.failed = false;
            pending.retrying = true;
        }
    }
    // A failed scan discarded the previous snapshot. Only retry cancellation
    // may need to reload the origin; cancelling that return must stop reading.
    pub fn retry_origin(&self, pane: &RealPaneListing) -> Option<usize> {
        let pending = self.pending.as_ref()?;
        let i = self.origin()?;
        (pending.retrying
            && pending.generation == pane.generation()
            && pending.folder != self.visits[i].folder)
            .then_some(i)
    }
    pub fn clear_request(&mut self) {
        self.pending = None;
    }
    pub fn pending_index(&self) -> Option<usize> {
        self.pending.as_ref()?.index
    }
    pub fn take_streamed(&mut self) -> Option<Bookmark> {
        self.pending.as_mut()?.streamed.take()
    }
    pub fn has_streamed(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.streamed.is_some())
    }
    pub fn resume_streamed(&mut self, saved: Bookmark) {
        self.resuming = Some(saved);
    }
    pub fn selection_superseded(&self, revision: u64) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|request| request.input_revision != revision)
    }
    pub fn ready(&mut self, pane: &RealPaneListing) -> bool {
        let Some(request) = &mut self.pending else {
            return false;
        };
        request.failed = matches!(pane.phase(), PanePhase::Failed(_));
        request.generation == pane.generation()
            && matches!(pane.phase(),PanePhase::Ready{location}|PanePhase::Disconnected{location,..} if location.as_folder()==Some(&request.folder))
    }
    pub fn commit(&mut self, pane: &RealPaneListing) -> Option<Bookmark> {
        let request = self.pending.take()?;
        let index = if let Some(i) = request.index {
            i
        } else if let Some(i) = self.current
            && self.visits[i].folder == request.folder
        {
            i
        } else {
            self.visits.truncate(self.current.map_or(0, |i| i + 1));
            if self.visits.len() == LIMIT {
                self.visits.remove(0);
            }
            self.last_id = self.last_id.checked_add(1).expect("visit IDs exhausted");
            self.visits.push(Visit {
                retired: false,
                id: self.last_id,
                folder: request.folder,
                bookmark: None,
                hidden: false,
            });
            self.visits.len() - 1
        };
        self.current = Some(index);
        self.visits[index].retired = false;
        self.visits[index].hidden = pane.show_hidden();
        // Even an empty selection on a suspended stream has priority.
        request.streamed.or(self.visits[index].bookmark.take())
    }
}

pub fn draw(
    p: &mut Painter,
    skin: Skin,
    pal: &Palette,
    enabled: [bool; 4],
    hover: Option<Control>,
    held: Option<Control>,
) {
    for (i, control) in CONTROLS.into_iter().enumerate() {
        let r = skin.nav_rect(i);
        if enabled[i] && hover == Some(control) {
            p.rbox(
                r,
                skin.radius,
                if held == hover { pal.press } else { pal.hover },
            );
        }
        let icon = match control {
            Control::Back => glyph::BACK,
            Control::Forward => glyph::FORWARD,
            Control::Up => "M8 13V3M4 7l4-4 4 4",
            Control::Refresh => glyph::RELOAD,
        };
        // Chrome centres inside the bar less its single device-pixel rule.
        let cy = ((skin.title_h + skin.bar_h * 0.5) * p.scale - 0.5).round() / p.scale;
        p.icon(
            icon,
            skin.icon_size,
            r.cx(),
            cy,
            if enabled[i] {
                pal.text
            } else {
                mix(pal.bar, pal.faint, 0.55)
            },
        );
    }
}
