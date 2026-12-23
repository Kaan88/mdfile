use super::*;

const VIEWS: [(View, &str, &str); 3] = [
    (View::Details, "Details view", glyph::OUTLINE),
    (
        View::Grid,
        "Grid view",
        "M2.5 2.5h4.5v4.5H2.5zM9 2.5h4.5v4.5H9zM2.5 9h4.5v4.5H2.5zM9 9h4.5v4.5H9z",
    ),
    (View::Tree, "Tree view", glyph::TREE_VIEW),
];

#[derive(Clone, Copy)]
pub(super) struct PaintedViews {
    rect: Rect,
    generation: Generation,
    enabled: bool,
}

impl MdfileApp {
    pub(super) fn interrupt_view_press(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        if !matches!(self.pressed.held(), Some(Target::View(_))) {
            return false;
        }
        let consume = match event {
            Event::Key(k) => matches!(k.name, Some(KeyName::Enter | KeyName::Escape)),
            Event::MenuKey { .. } | Event::Text(_) | Event::Press { .. } | Event::Wheel { .. } => {
                true
            }
            _ => false,
        };
        let takes_over = consume
            || match event {
                Event::Key(_) | Event::ImeEnabled | Event::ImeDisabled | Event::Preedit(_) => true,
                #[cfg(feature = "a11y")]
                Event::Action(req) => matches!(
                    req.action,
                    accesskit::Action::Click
                        | accesskit::Action::Focus
                        | accesskit::Action::Expand
                        | accesskit::Action::Collapse
                ),
                _ => false,
            };
        if takes_over {
            self.release_press(cx);
        }
        consume
    }

    fn view_buttons_enabled(&self) -> bool {
        !self.tabs.awaiting_paint
            && !self.page_blocks_details()
            && self.queued_visit.is_none()
            && !self.address.active()
            && !self.details.composing()
            && !self.details.captured()
            && !self.details.blocks_listing()
            && !self.pages.captured()
            && !self.sidebar.captures_pointer()
            && self.pane.as_ref().is_some_and(|pane| {
                !pane.is_showing_previous() && matches!(pane.phase(), PanePhase::Ready { .. })
            })
    }

    fn view_buttons_live(&self, painted: PaintedViews) -> bool {
        painted.enabled
            && self
                .pane
                .as_ref()
                .is_some_and(|p| p.generation() == painted.generation)
            && self.view_buttons_enabled()
    }

    pub(super) fn invalidate_view_buttons(&mut self) {
        self.painted_views = None;
        if matches!(self.hover, Some(Target::View(_))) {
            self.hover = None;
        }
    }

    fn view_at(&self, rect: Rect, x: f32, y: f32) -> Option<Target> {
        VIEWS.iter().enumerate().find_map(|(i, (view, _, _))| {
            self.skin
                .status_view(rect, i)
                .contains(x, y)
                .then_some(Target::View(*view))
        })
    }

    pub(super) fn view_hover_at(&self, size: (f32, f32), x: f32, y: f32) -> Option<Target> {
        let painted = self.painted_views?;
        let available = self
            .pressed
            .held()
            .is_none_or(|target| matches!(target, Target::View(_)));
        if !available
            || painted.rect != self.skin.status_views(size)
            || !self.view_buttons_live(painted)
        {
            return None;
        }
        self.view_at(painted.rect, x, y)
    }

    pub(super) fn draw_view_buttons(&mut self, p: &mut Painter, size: (f32, f32)) {
        let Some(generation) = self.pane.as_ref().map(RealPaneListing::generation) else {
            self.invalidate_view_buttons();
            return;
        };
        let enabled = self.view_buttons_enabled();
        let paint = self.skin.status_views(size);
        let clip = p.clip(paint);
        p.restore(clip);
        let (left, top, right, bottom) = p.dev_rect(paint);
        if left < right
            && top < bottom
            && clip.0 <= left
            && clip.1 <= top
            && clip.2 >= right
            && clip.3 >= bottom
        {
            self.painted_views = Some(PaintedViews {
                rect: paint,
                generation,
                enabled,
            });
        } else if !enabled && let Some(painted) = &mut self.painted_views {
            // A clipped frame can dim a button without covering the whole strip.
            painted.enabled = false;
        }
        for (index, (view, _, icon)) in VIEWS.into_iter().enumerate() {
            let r = self.skin.status_view(paint, index);
            let target = Target::View(view);
            let current = self.details.view() == view;
            let fill = if enabled && self.pressed.is(&target) && self.hover == Some(target) {
                self.pal.press
            } else if current {
                self.pal.on
            } else if enabled && self.hover == Some(target) {
                self.pal.hover
            } else {
                self.pal.bar
            };
            p.rbox(r, self.skin.small_radius, fill);
            let color = if !enabled {
                self.pal.faint
            } else if current {
                self.pal.text
            } else {
                self.pal.muted
            };
            p.icon(icon, 14., r.cx(), r.cy(), color);
        }
    }

    pub(super) fn view_button_input(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        let geometry = self.skin.status_views(cx.size());
        let live = self
            .painted_views
            .is_some_and(|p| p.rect == geometry && self.view_buttons_live(p));
        let held = matches!(self.pressed.held(), Some(Target::View(_)));
        match *event {
            Event::PointerMove { x, y } => {
                let next = self.view_hover_at(cx.size(), x, y);
                if next.is_some() || matches!(self.hover, Some(Target::View(_))) {
                    if self.hover != next {
                        self.redraw_target(cx, self.hover);
                        self.hover = next;
                        if held && next.is_some() {
                            self.details.clear_hover();
                            cx.request_redraw_all();
                        } else {
                            cx.request_redraw(geometry);
                        }
                    }
                    // Uncaptured motion still clears hover in the pane and address.
                    return held;
                }
            }
            Event::PointerLeave if matches!(self.hover, Some(Target::View(_))) => {
                self.hover = None;
                cx.request_redraw(geometry);
                return held;
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } if !self.home()
                && !self.address.active()
                && self.pressed.held().is_none()
                && let Some(target) = self.view_at(geometry, x, y) =>
            {
                self.details_disarmed = true;
                self.details.disarm_file_click();
                cx.forget_click();
                if live {
                    self.pressed.press(target);
                    cx.request_redraw(geometry);
                }
                return true;
            }
            Event::Release {
                x,
                y,
                button: Button::Left,
            } if held => {
                let target = live.then(|| self.view_at(geometry, x, y)).flatten();
                if let Some(Target::View(view)) = self.pressed.release(target.as_ref()) {
                    self.select_view(cx, view);
                }
                cx.request_redraw(geometry);
                return true;
            }
            #[cfg(feature = "a11y")]
            Event::Action(ref req)
                if let Some((view, _, _)) = VIEWS
                    .iter()
                    .find(|(_, label, _)| self.view_button_id(label) == Some(req.target_node)) =>
            {
                if live && req.action == accesskit::Action::Click {
                    self.release_press(cx);
                    self.select_view(cx, *view);
                }
                return true;
            }
            _ => {}
        }
        held && matches!(event, Event::PointerMove { .. } | Event::PointerLeave)
    }

    pub(super) fn select_view(&mut self, cx: &mut impl InputHost, view: View) {
        self.details_disarmed = true;
        self.sidebar.blur();
        self.pages.blur();
        if self.details.view() != view {
            self.details.set_view(view);
            self.commit_tab(true);
        } else {
            self.details.focus_rows();
        }
        self.sync_tree(cx);
        cx.cancel_ime_composition();
        cx.clear_ime_focus();
        cx.request_redraw_all();
    }

    #[cfg(feature = "a11y")]
    fn view_button_id(&self, label: &str) -> Option<accesskit::NodeId> {
        let generation = self.pane.as_ref()?.generation().get();
        let id = a11y::id(&format!("{label}.{generation}"));
        Some(self.details.pane_ids().scope(id))
    }

    #[cfg(feature = "a11y")]
    pub(super) fn view_button_nodes(
        &self,
        tree: &mut a11y::Tree,
        children: &mut Vec<accesskit::NodeId>,
    ) {
        let Some(painted) = self
            .painted_views
            .filter(|_| !self.home() && !self.tabs.awaiting_paint)
        else {
            return;
        };
        for (index, (view, label, _)) in VIEWS.into_iter().enumerate() {
            let Some(id) = self.view_button_id(label) else {
                return;
            };
            let mut node = a11y::button(
                label,
                label,
                self.skin.status_view(painted.rect, index),
                !self.view_buttons_live(painted),
            );
            node.remove_action(accesskit::Action::Focus);
            node.set_toggled(if self.details.view() == view {
                accesskit::Toggled::True
            } else {
                accesskit::Toggled::False
            });
            tree.add(id, node);
            children.push(id);
        }
    }
}
