use super::*;
use crate::measure::Paint;
use mdshared_app::dirlist::Kind;

impl Details {
    pub fn sidebar_reservation(&self) -> f32 {
        self.skin.sidebar_w
    }

    pub fn measurement(&self, pane: &RealPaneListing, damage: Rect) -> Option<Paint> {
        let body = self.body;
        let mut last = self.rows;
        last.scroll = last.max_scroll();
        // Paint populates hits even under a partial clip. Require damage
        // covering the body, not a title-only redraw or an off-screen row.
        if self.blocks_listing()
            || self.hits.is_empty()
            || self.hits.len() != self.rows.visible().len()
            || body.w <= 0.
            || body.h < last.row_h
            || damage.x > body.x
            || damage.y > body.y
            || damage.right() < body.right()
            || damage.bottom() < body.bottom()
            || last.count != pane.row_count()
            || last.visible().end != last.count
            || pane.row(last.count - 1).is_none()
        {
            return None;
        }
        Some(Paint {
            rows: last.count,
            complete: matches!(pane.phase(), PanePhase::Ready { .. }),
            drawn: self.hits.len(),
            files: self.painted_files,
            offset: self.rows.scroll,
        })
    }

    pub fn position_files(&mut self, pane: &RealPaneListing) -> Option<f32> {
        // Name ascending groups folders first. Find the boundary without
        // walking a large view on the event thread.
        let mut start = 0;
        let mut end = pane.row_count();
        while start < end {
            let mid = start + (end - start) / 2;
            if pane.row(mid)?.kind == Kind::Folder {
                start = mid + 1;
            } else {
                end = mid;
            }
        }
        let top = start as f32 * self.rows.row_h;
        if top + 3. * self.rows.row_h > self.rows.max_scroll() {
            return None;
        }
        self.rows.scroll = top;
        self.pointer = (self.body.cx(), self.body.cy());
        Some(top)
    }

    pub fn wheel_step(
        &mut self,
        pane: &mut RealPaneListing,
        top: f32,
        down: &mut bool,
        now: Instant,
    ) -> Option<f32> {
        let distance = 3. * self.rows.row_h;
        let before = self.rows.scroll;
        if before + distance > self.rows.max_scroll() {
            *down = false;
        } else if before - distance < top {
            *down = true;
        }
        let event = Event::Wheel {
            dx: 0.,
            dy: if *down { -distance } else { distance },
            precise: false,
        };
        let effect = self.route_owned_input(pane, &event, Mods::default(), now, false);
        (effect.accepted && before != self.rows.scroll && self.rows.scroll >= top)
            .then_some(self.rows.scroll)
    }
}
