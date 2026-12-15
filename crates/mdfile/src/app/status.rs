use super::*;

const VIEWS: [(View, &str, &str); 2] = [
    (View::Details, "Details view", glyph::OUTLINE),
    (
        View::Grid,
        "Grid view",
        "M2.5 2.5h4.5v4.5H2.5zM9 2.5h4.5v4.5H9zM2.5 9h4.5v4.5H2.5zM9 9h4.5v4.5H9z",
    ),
];

impl MdfileApp {
    pub(super) fn interrupt_view_press(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        if !matches!(self.pressed.held(), Some(Target::View(_))) {
            return false;
        }
        let takes_over = match event {
            Event::Key(_)
            | Event::MenuKey { .. }
            | Event::Text(_)
            | Event::ImeEnabled
            | Event::Preedit(_)
            | Event::Press { .. } => true,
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
        // Enter interrupting the gesture does not belong to the selected row.
        matches!(event, Event::Key(k) if k.name == Some(KeyName::Enter))
    }

    fn view_buttons_enabled(&self) -> bool {
        !self.tabs.awaiting_paint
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

    pub(super) fn draw_view_buttons(&mut self, p: &mut Painter, size: (f32, f32)) {
        let paint = self.skin.status_views(size);
        let clip = p.clip(paint);
        p.restore(clip);
        let (left, top, right, bottom) = p.dev_rect(paint);
        if self.home() {
            self.painted_views = None;
            return;
        }
        if left < right
            && top < bottom
            && clip.0 <= left
            && clip.1 <= top
            && clip.2 >= right
            && clip.3 >= bottom
        {
            self.painted_views = Some(paint);
        }
        let enabled = self.view_buttons_enabled();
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
        let live = self.painted_views == Some(geometry) && self.view_buttons_enabled();
        let skin = self.skin;
        let hit = |x, y| {
            VIEWS.iter().enumerate().find_map(|(i, (view, _, _))| {
                skin.status_view(geometry, i)
                    .contains(x, y)
                    .then_some(*view)
            })
        };
        let held = matches!(self.pressed.held(), Some(Target::View(_)));
        match *event {
            Event::PointerMove { x, y } => {
                let next = live.then(|| hit(x, y)).flatten().map(Target::View);
                if next.is_some() || matches!(self.hover, Some(Target::View(_))) {
                    if self.hover != next {
                        self.redraw_target(cx, self.hover);
                        self.hover = next;
                        if next.is_some() {
                            self.details.clear_hover();
                            self.sidebar.input(event);
                            cx.set_cursor(mdshared_ui::cursor::Cursor::default());
                            cx.request_redraw_all();
                        } else {
                            cx.request_redraw(geometry);
                        }
                    }
                    return next.is_some() || held;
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
                && let Some(view) = hit(x, y) =>
            {
                self.details_disarmed = true;
                self.details.disarm_file_click();
                cx.forget_click();
                if live {
                    self.pressed.press(Target::View(view));
                    cx.request_redraw(geometry);
                }
                return true;
            }
            Event::Release {
                x,
                y,
                button: Button::Left,
            } if held => {
                let target = live.then(|| hit(x, y)).flatten().map(Target::View);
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
                    .find(|(_, label, _)| self.view_button_id(label) == req.target_node) =>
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

    fn select_view(&mut self, cx: &mut impl InputHost, view: View) {
        if self.details.view() != view {
            self.details_disarmed = true;
            self.sidebar.blur();
            self.pages.blur();
            self.details.set_view(view);
            self.commit_tab(true);
            cx.clear_ime_focus();
            cx.request_redraw_all();
        }
    }

    #[cfg(feature = "a11y")]
    fn view_button_id(&self, label: &str) -> accesskit::NodeId {
        self.details.pane_ids().scope(a11y::id(label))
    }

    #[cfg(feature = "a11y")]
    pub(super) fn view_button_nodes(
        &self,
        tree: &mut a11y::Tree,
        children: &mut Vec<accesskit::NodeId>,
    ) {
        let Some(r) = self
            .painted_views
            .filter(|_| !self.home() && !self.tabs.awaiting_paint)
        else {
            return;
        };
        for (index, (view, label, _)) in VIEWS.into_iter().enumerate() {
            let id = self.view_button_id(label);
            let mut node = a11y::button(
                label,
                label,
                self.skin.status_view(r, index),
                !self.view_buttons_enabled(),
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
