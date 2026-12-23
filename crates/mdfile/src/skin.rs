//! Visual metrics, radii, and style choices for mdfile (PLAN §3.1, §4a).
//!
//! Every size and radius used by mdfile's layout and drawing comes from [`Skin`] rather than
//! scattered constants. M1 ships one skin: [`Skin::look_a`] (the mdview/mdedit family look).

use mdshared_ui::chrome;
use mdshared_ui::gfx::{Rect, Rgb, rgb};
use mdshared_ui::window;

/// Shape of tabs in the title row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabShape {
    /// Look A: active tab joins the bar with outward curved corners.
    Curved,
    /// Reserved for Look B (PLAN §4a): flat rounded tab.
    #[allow(dead_code)]
    Flat,
}

/// Selection highlight style in lists and sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionStyle {
    /// Look A: tinted row fill.
    Fill,
    /// Reserved for Look B (PLAN §4a): tinted fill plus leading accent pill.
    #[allow(dead_code)]
    FillAndPill,
}

/// Complete metric and style specification for a look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Skin {
    // Window geometry
    pub window_default_w: f32,
    pub window_default_h: f32,
    pub window_min_w: f32,
    pub window_min_h: f32,

    // Chrome heights and widths
    pub title_h: f32,
    pub bar_h: f32,
    pub status_h: f32,
    pub status_view_width: f32,
    pub status_view_height: f32,
    pub status_view_gap: f32,
    pub status_right: f32,
    pub sidebar_w: f32,
    pub win_btn_w: f32,
    pub title_end_gap: f32,
    pub address_x: f32,
    pub nav_width: f32,
    pub nav_gap: f32,
    /// A pane's own strip while the tab is split (mockup 08 `.pstrip`).
    pub strip_h: f32,
    pub strip_font: f32,
    pub nav_left: f32,
    pub address_h: f32,
    pub address_min: f32,
    pub address_right: f32,
    pub address_footer: f32,
    pub folder_light: Rgb,
    pub folder_dark: Rgb,

    // Title-row logo badge
    pub logo_x: f32,
    pub logo_y: f32,
    pub logo_size: f32,
    pub logo_radius: f32,
    pub logo_bg: Rgb,
    pub logo_icon_size: f32,

    // Tabs
    pub tabs_left: f32,
    pub tab_h: f32,
    pub tab_min_w: f32,
    pub tab_max_w: f32,
    pub tab_floor_w: f32,

    // Lists and panes
    pub header_h: f32,
    pub row_h: f32,
    pub row_inset: f32,
    pub rows_pad: f32,
    pub name_pad: f32,
    pub icon_size: f32,
    pub cell_pad: f32,
    pub column_widths: [f32; 4],
    pub column_min: [f32; 4],
    pub secondary_size: f32,
    pub sort_size: f32,
    pub row_hover: [Rgb; 2],
    pub tree_indent: f32,
    pub tree_chevron: f32,
    pub tree_chevron_gap: f32,
    pub tree_status_offset: f32,
    pub sidebar_row_h: f32,
    pub sidebar_drive_h: f32,
    pub sidebar_inset: f32,
    pub sidebar_pad: f32,
    pub sidebar_gap: f32,
    pub sidebar_icon: f32,
    pub sidebar_meter_w: f32,
    pub sidebar_meter_h: f32,
    pub sidebar_title_y: f32,
    pub sidebar_space_y: f32,
    pub sidebar_meter_y: f32,
    pub page_heading: f32,
    pub page_icon: f32,
    pub page_button: f32,
    pub page_gap: f32,
    pub page_banner: f32,
    pub page_progress: f32,

    // Typography
    pub font_size: f32,
    pub title_font_size: f32,

    // Corner radii
    pub radius: f32,
    pub small_radius: f32,
    pub tab_radius: f32,

    // Style switches (PLAN §4a)
    pub tab_shape: TabShape,
    pub selection_style: SelectionStyle,
    pub content_rounded_layer: bool,
    pub backdrop: bool,
}

impl Skin {
    /// Look A: the mdview/mdedit family look (PLAN §3.1, §4, `docs/mockups/kit.css`).
    pub const fn look_a() -> Self {
        Self {
            window_default_w: 1280.0,
            window_default_h: 800.0,
            window_min_w: 640.0,
            window_min_h: 420.0,

            title_h: chrome::TITLE_H,
            bar_h: chrome::BAR_H,
            status_h: 26.0,
            status_view_width: 24.0,
            status_view_height: 20.0,
            status_view_gap: 10.0,
            status_right: 8.0,
            sidebar_w: 240.0,
            win_btn_w: chrome::WIN_BTN_W,
            title_end_gap: 8.0,
            address_x: 164.0,
            nav_width: 36.,
            nav_gap: 2.,
            strip_h: 28.,
            strip_font: 12.5,
            nav_left: 8.,
            address_h: 32.0,
            address_min: 200.0,
            // Measured Look A command strip: 8 gap, 240 search, remaining actions.
            address_right: 731.34375,
            address_footer: 33.0,
            folder_light: rgb(0xc8901a),
            folder_dark: rgb(0xdcab3f),

            logo_x: 14.0,
            logo_y: 9.0,
            logo_size: 22.0,
            logo_radius: 5.0,
            logo_bg: rgb(0x2b5fab),
            logo_icon_size: 13.0,

            tabs_left: chrome::TABS_LEFT,
            tab_h: 34.0,
            tab_min_w: chrome::TAB_MIN,
            tab_max_w: chrome::TAB_MAX,
            tab_floor_w: chrome::TAB_FLOOR,

            header_h: 30.0,
            row_h: 28.0,
            row_inset: 4.0,
            rows_pad: 2.0,
            name_pad: 8.0,
            icon_size: 16.0,
            cell_pad: 10.0,
            column_widths: [180., 150., 190., 90.],
            column_min: [180., 80., 60., 50.],
            secondary_size: 12.,
            sort_size: 10.,
            row_hover: [rgb(0xececec), rgb(0x2b2b2b)],
            tree_indent: 16.0,
            tree_chevron: 12.0,
            tree_chevron_gap: 6.0,
            tree_status_offset: 20.0,
            sidebar_row_h: 28.0,
            sidebar_drive_h: 42.0,
            sidebar_inset: 6.0,
            sidebar_pad: 12.0,
            sidebar_gap: 8.0,
            sidebar_icon: 16.0,
            sidebar_meter_w: 118.0,
            sidebar_meter_h: 3.0,
            sidebar_title_y: 13.0,
            sidebar_space_y: 29.375,
            sidebar_meter_y: 32.0,
            page_heading: 17.,
            page_icon: 40.,
            page_button: 28.,
            page_gap: 10.,
            page_banner: 41.,
            page_progress: 2.,

            font_size: 13.0,
            title_font_size: 13.0,

            radius: 6.0,
            small_radius: 4.0,
            tab_radius: 8.0,

            tab_shape: TabShape::Curved,
            selection_style: SelectionStyle::Fill,
            content_rounded_layer: false,
            backdrop: false,
        }
    }

    pub fn sidebar_metrics(self) -> mdshared_ui::pane::Metrics {
        mdshared_ui::pane::Metrics::new()
            .with_head_h(self.sidebar_row_h)
            .with_row_pitch(self.sidebar_row_h + 1.0)
            .with_row_h(self.sidebar_row_h)
            .with_row_radius(self.radius - 1.0)
            .with_accent_inset(self.radius)
            .with_accent_radius(2.0)
    }

    pub fn sidebar_rect(self, window: Rect, hidden: bool) -> Rect {
        let top = self.title_h + self.bar_h;
        let w = if hidden || window.w < 700.0 {
            0.0
        } else {
            self.sidebar_w
        };
        Rect::new(
            window.x,
            window.y + top,
            w,
            (window.h - top - self.status_h).max(0.0),
        )
    }

    /// Title row rectangle across the top of a window `w` logical px wide.
    pub fn title_rect(&self, w: f32) -> Rect {
        Rect::new(0.0, 0.0, w, self.title_h)
    }

    /// Command bar rectangle directly under the title row.
    pub fn bar_rect(&self, w: f32) -> Rect {
        Rect::new(0.0, self.title_h, w, self.bar_h)
    }

    pub fn status_views(&self, (w, h): (f32, f32)) -> Rect {
        let width = 3. * self.status_view_width + 2. * self.status_view_gap;
        Rect::new(
            w - self.status_right - width,
            // Look A centers the controls below the status bar's top rule.
            h - (self.status_h + self.status_view_height - 1.) / 2.,
            width,
            self.status_view_height,
        )
    }

    pub fn status_view(&self, r: Rect, index: usize) -> Rect {
        Rect::new(
            r.x + index as f32 * (self.status_view_width + self.status_view_gap),
            r.y,
            self.status_view_width,
            r.h,
        )
    }

    pub fn nav_rect(&self, index: usize) -> Rect {
        Rect::new(
            self.nav_left + index as f32 * (self.nav_width + self.nav_gap),
            self.address_rect(self.window_default_w).y,
            self.nav_width,
            self.address_h,
        )
    }

    pub fn address_rect(&self, w: f32) -> Rect {
        let available = (w - self.address_x).max(0.0);
        Rect::new(
            self.address_x,
            self.title_h + (self.bar_h - 1.0 - self.address_h) / 2.0,
            (available - self.address_right)
                .max(self.address_min)
                .min(available),
            self.address_h,
        )
    }

    pub fn address_menu(&self) -> mdshared_ui::menu::Look {
        let mut look = mdshared_ui::menu::Look::ROUNDED;
        look.radius = self.tab_radius;
        look.row = self.address_h;
        look.pad = self.radius;
        look.inset = self.radius;
        look.hover_radius = self.radius - 1.0;
        look.soft_shadow = true;
        look.text = self.font_size + 0.5;
        look
    }

    /// Logo badge rectangle in the title row.
    pub fn logo_rect(&self) -> Rect {
        Rect::new(self.logo_x, self.logo_y, self.logo_size, self.logo_size)
    }

    /// Rectangle of caption button `n` counted from the right edge (`0` = Close, `1` = Max,
    /// `2` = Min), sized strictly from this skin.
    pub fn caption_rect(&self, w: f32, n: usize) -> Rect {
        Rect::new(
            w - (n as f32 + 1.0) * self.win_btn_w,
            0.0,
            self.win_btn_w,
            self.title_h,
        )
    }

    /// Maximum width available for title text before the caption buttons (or right edge on macOS).
    pub fn title_max_w(&self, w: f32, native_frame: bool) -> f32 {
        let caption_total_w = if native_frame {
            0.0
        } else {
            3.0 * self.win_btn_w
        };
        (w - self.tabs_left - caption_total_w - self.title_end_gap).max(0.0)
    }

    /// Hit rectangle reported to Windows 11 Snap Layouts for the maximize button, inset clear of
    /// the top resize band while the window is restored.
    pub fn maximize_snap_rect(&self, w: f32, maximized: bool) -> Rect {
        let mut r = self.caption_rect(w, 1);
        if !maximized {
            r.y += window::EDGE;
            r.h -= window::EDGE;
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn look_a_matches_plan_metrics() {
        let s = Skin::look_a();
        assert_eq!(s.window_default_w, 1280.0);
        assert_eq!(s.window_default_h, 800.0);
        assert_eq!(s.window_min_w, 640.0);
        assert_eq!(s.window_min_h, 420.0);
        assert_eq!(s.title_h, 40.0);
        assert_eq!(s.bar_h, 44.0);
        assert_eq!(s.status_h, 26.0);
        assert_eq!(s.sidebar_w, 240.0);
        assert_eq!(s.header_h, 30.0);
        assert_eq!(s.row_h, 28.0);
        assert_eq!(s.tree_indent, 16.0);
        assert_eq!(s.tree_chevron, 12.0);
        assert_eq!(s.tree_chevron_gap, 6.0);
        assert_eq!(s.tree_status_offset, 20.0);
        assert_eq!(s.radius, 6.0);
        assert_eq!(s.tab_shape, TabShape::Curved);
        assert_eq!(s.selection_style, SelectionStyle::Fill);
        assert!(!s.content_rounded_layer);
        assert!(!s.backdrop);
    }

    #[test]
    fn layout_rects_stack_without_overlap() {
        let s = Skin::look_a();
        let title = s.title_rect(1280.0);
        let bar = s.bar_rect(1280.0);

        assert_eq!(title.y, 0.0);
        assert_eq!(title.h, s.title_h);
        assert_eq!(bar.y, title.h);
        assert_eq!(bar.h, s.bar_h);
    }

    #[test]
    fn caption_buttons_pack_from_right_edge() {
        let s = Skin::look_a();
        let close = s.caption_rect(1000.0, 0);
        let max = s.caption_rect(1000.0, 1);
        let min = s.caption_rect(1000.0, 2);

        assert_eq!(close.x + close.w, 1000.0);
        assert_eq!(max.x + max.w, close.x);
        assert_eq!(min.x + min.w, max.x);
        assert_eq!(close.h, s.title_h);
    }
}
