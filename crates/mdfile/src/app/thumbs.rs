//! Keeps the one thumbnail controller in step with the pane. The pane is the
//! authority: every draw and every listing poll compare against it first.

use super::*;
use crate::gridview::thumbnail::{Controller, Local, Source};
use mdfile_core::{location::PathRoot, state::ResidencyId};
use std::sync::atomic::AtomicBool;

/// Whose rows the controller serves, and the scan behind them.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Shown {
    tab: Option<ResidencyId>,
    generation: Generation,
    scan: u64,
}

type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
pub(super) struct Thumbs {
    controller: Option<Controller>,
    shown: Option<Shown>,
    start: Option<(Arc<dyn Source>, Wake)>,
}

impl Thumbs {
    /// Starts no thread and reads nothing until a Grid asks for a picture.
    pub fn start(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        if cfg!(windows) {
            self.start_with(Arc::new(Local), wake);
        }
    }

    pub fn start_with(&mut self, source: Arc<dyn Source>, wake: impl Fn() + Send + Sync + 'static) {
        let wake: Wake = Arc::new(wake);
        let ring = wake.clone();
        self.controller = Some(Controller::with_source(source.clone(), move || ring()));
        self.shown = None;
        self.start = Some((source, wake));
    }

    /// For the other pane of a split tab. It starts nothing until that pane shows a Grid.
    pub fn sibling(&self) -> Self {
        let mut other = Self::default();
        if let Some((source, wake)) = self.start.clone() {
            other.start_with(source, move || wake());
        }
        other
    }

    /// Two panes together keep no more pictures than one.
    pub fn share(&mut self, shared: bool) {
        if let Some(controller) = &mut self.controller {
            controller.share(shared);
        }
    }

    /// Cancel all work and free every picture. A blocked read keeps its thread.
    pub fn retire(&mut self) {
        if self.shown.take().is_some()
            && let Some(controller) = &mut self.controller
        {
            controller.retire();
        }
    }

    pub fn poll(&mut self) -> bool {
        self.controller.as_mut().is_some_and(Controller::changed)
    }

    /// The controller only while it serves the pane's rows.
    pub fn controller(&mut self) -> Option<&mut Controller> {
        self.shown?;
        self.controller.as_mut()
    }

    fn sync(
        &mut self,
        tab: Option<ResidencyId>,
        pane: &mut RealPaneListing,
        retirement: impl FnOnce(char) -> Arc<AtomicBool>,
    ) {
        let Some(controller) = &mut self.controller else {
            return;
        };
        let touched = pane.take_touched();
        let place = match pane.phase() {
            PanePhase::Ready { location } if !pane.reachability().is_remote_location(location) => {
                location.as_folder().zip(pane.scan())
            }
            _ => None,
        };
        let Some((folder, scan)) = place.filter(|(f, _)| !matches!(f.root(), PathRoot::Unc { .. }))
        else {
            self.retire();
            return;
        };
        let next = Shown {
            tab,
            generation: pane.generation(),
            scan: scan.serial,
        };
        let same = |s: Shown| s.tab == next.tab && s.generation == next.generation;
        if !self.shown.is_some_and(same) || !controller.active() {
            let gone = match folder.root() {
                PathRoot::Drive(letter) => retirement(*letter),
                _ => Arc::default(),
            };
            controller.open(&folder.to_path_buf(), scan.wall, gone);
        } else {
            controller.touch(&touched);
            if self.shown != Some(next) {
                controller.refresh(scan.wall);
            }
        }
        self.shown = Some(next);
    }
}

impl MdfileApp {
    /// Call after anything that can replace the rows, and before painting them.
    pub(super) fn sync_thumbnails(&mut self) {
        match &mut self.pane {
            Some(pane) if self.details.grid_view() => {
                self.thumbs
                    .sync(self.tabs.active, pane, |c| self.places.retirement(c));
            }
            _ => self.thumbs.retire(),
        }
    }
}
