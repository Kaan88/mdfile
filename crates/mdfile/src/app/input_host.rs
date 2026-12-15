//! Window services used by input and worker routing. Tests substitute only
//! the host; the production coordinator owns focus, routing and dispatch.
use super::*;
use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::Gfx;

pub(super) trait InputHost {
    #[cfg(feature = "a11y")]
    fn accessibility_accepts(&self, node: accesskit::NodeId) -> bool;
    fn now(&self) -> Instant;
    fn size(&self) -> (f32, f32);
    fn focused(&self) -> bool;
    fn mods(&self) -> Mods;
    fn gfx(&mut self) -> Option<&mut Gfx> {
        None
    }
    fn sender(&self) -> impl Fn(Msg) + Send + Sync + 'static;
    fn address_input(&mut self, address: &mut AddressBar, event: &Event) -> (bool, Option<Action>);
    fn schedule_address(&mut self, address: &AddressBar);
    fn request_redraw(&mut self, rect: Rect);
    fn request_redraw_all(&mut self);
    fn cancel_ime_composition(&mut self);
    fn clear_ime_focus(&mut self);
    fn forget_click(&mut self) {}
    fn set_cursor(&mut self, cursor: Cursor);
    fn set_dark(&mut self, dark: bool);
    fn timer_at(&mut self, name: &str, at: Instant);
    fn cancel_timer(&mut self, name: &str);
}

impl InputHost for Cx<'_, Msg> {
    #[cfg(feature = "a11y")]
    fn accessibility_accepts(&self, node: accesskit::NodeId) -> bool {
        Cx::accessibility_accepts(self, node)
    }
    fn now(&self) -> Instant {
        self.now()
    }
    fn size(&self) -> (f32, f32) {
        self.size()
    }
    fn focused(&self) -> bool {
        self.focused()
    }
    fn mods(&self) -> Mods {
        self.mods()
    }
    fn gfx(&mut self) -> Option<&mut Gfx> {
        Cx::gfx(self)
    }
    fn sender(&self) -> impl Fn(Msg) + Send + Sync + 'static {
        let proxy = self.proxy();
        move |msg| {
            proxy.send(msg);
        }
    }
    fn address_input(&mut self, address: &mut AddressBar, event: &Event) -> (bool, Option<Action>) {
        address.input(self, event)
    }
    fn schedule_address(&mut self, address: &AddressBar) {
        address.schedule(self);
    }
    fn request_redraw(&mut self, rect: Rect) {
        self.request_redraw(rect);
    }
    fn request_redraw_all(&mut self) {
        self.request_redraw_all();
    }
    fn cancel_ime_composition(&mut self) {
        self.cancel_ime_composition();
    }
    fn clear_ime_focus(&mut self) {
        self.set_ime_focus(None);
    }
    fn forget_click(&mut self) {
        Cx::forget_click(self);
    }
    fn set_cursor(&mut self, cursor: Cursor) {
        self.set_cursor(cursor);
    }
    fn set_dark(&mut self, dark: bool) {
        self.set_dark(dark);
    }
    fn timer_at(&mut self, name: &str, at: Instant) {
        self.timer_at(name, at);
    }
    fn cancel_timer(&mut self, name: &str) {
        self.cancel_timer(name);
    }
}
