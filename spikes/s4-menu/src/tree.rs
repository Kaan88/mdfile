//! The shell's menu as a plain tree: what the helper reads out of the built `HMENU`, and what the
//! driver prints and counts. Platform-free: the helper fills it from Win32 values, but every rule
//! that turns those values into meaning (flags, labels, special bitmaps) lives here, with tests.

use serde::{Deserialize, Serialize};

/// The first command id handed to `QueryContextMenu` (Sprawl's `FIRST`).
pub const FIRST_ID: u32 = 1;
/// The last command id handed to `QueryContextMenu` (Sprawl's 0x7FFF).
pub const LAST_ID: u32 = 0x7FFF;

// MENUITEMINFO fType bits (WinUser.h)
pub const MFT_BITMAP: u32 = 0x0004;
pub const MFT_MENUBARBREAK: u32 = 0x0020;
pub const MFT_MENUBREAK: u32 = 0x0040;
pub const MFT_OWNERDRAW: u32 = 0x0100;
pub const MFT_RADIOCHECK: u32 = 0x0200;
pub const MFT_SEPARATOR: u32 = 0x0800;
// MENUITEMINFO fState bits
pub const MFS_DISABLED: u32 = 0x0003; // MFS_GRAYED is the same value
pub const MFS_CHECKED: u32 = 0x0008;
pub const MFS_DEFAULT: u32 = 0x1000;

/// What an entry is, as far as a menu drawn by mdfile is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A command with readable text.
    Command,
    /// A submenu with readable text.
    Submenu,
    Separator,
    /// Drawn by its handler (`MFT_OWNERDRAW`): no text mdfile can show. Becomes "More from…".
    OwnerDrawn,
    /// A bitmap instead of text (`MFT_BITMAP`): nothing mdfile can show either.
    BitmapOnly,
    /// Neither text nor any of the above: an entry the reader could not make sense of.
    Empty,
    /// `GetMenuItemInfoW` itself failed.
    Unreadable,
}

impl Kind {
    /// Can mdfile draw this entry itself (text or a separator)?
    pub fn mergeable(self) -> bool {
        matches!(self, Kind::Command | Kind::Submenu | Kind::Separator)
    }
}

/// The raw values the helper read for one entry (MENUITEMINFOW), before interpretation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Raw {
    pub ftype: u32,
    pub fstate: u32,
    pub id: u32,
    pub has_submenu: bool,
    pub text: String,
    /// `hbmpItem` as a number: 0 none, -1 `HBMMENU_CALLBACK`, 1..=11 the system's own, else a real bitmap.
    pub hbmp_item: isize,
    pub hbmp_unchecked: isize,
}

/// What `hbmpItem` (or a checkmark bitmap) holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BitmapRef {
    None,
    /// `HBMMENU_CALLBACK`: the handler draws the icon on `WM_DRAWITEM`; no pixels to read.
    Callback,
    /// `HBMMENU_SYSTEM`, `HBMMENU_POPUP_CLOSE`… (1 to 11): menu-bar glyphs, not icons.
    System(u8),
    /// A real `HBITMAP` whose pixels can be read.
    Real,
}

pub fn bitmap_ref(h: isize) -> BitmapRef {
    match h {
        0 => BitmapRef::None,
        -1 => BitmapRef::Callback,
        1..=11 => BitmapRef::System(h as u8),
        _ => BitmapRef::Real,
    }
}

/// An entry's label split the way a menu shows it: "&Open with\tCtrl+O" → ("Open with", 'O', "Ctrl+O").
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Label {
    pub text: String,
    pub mnemonic: Option<char>,
    pub accel: Option<String>,
}

pub fn parse_label(raw: &str) -> Label {
    let (body, accel) = match raw.split_once('\t') {
        Some((b, a)) => (b, Some(a.trim().to_string()).filter(|a| !a.is_empty())),
        None => (raw, None),
    };
    let mut text = String::with_capacity(body.len());
    let mut mnemonic = None;
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            match chars.next() {
                Some('&') => text.push('&'),
                Some(n) => {
                    if mnemonic.is_none() {
                        mnemonic = Some(n.to_ascii_uppercase());
                    }
                    text.push(n);
                }
                None => {}
            }
        } else {
            text.push(c);
        }
    }
    Label {
        text: text.trim().to_string(),
        mnemonic,
        accel,
    }
}

pub fn classify(r: &Raw) -> Kind {
    if r.ftype & MFT_SEPARATOR != 0 {
        return Kind::Separator;
    }
    if r.ftype & MFT_OWNERDRAW != 0 {
        return Kind::OwnerDrawn;
    }
    if r.ftype & MFT_BITMAP != 0 {
        return Kind::BitmapOnly;
    }
    if parse_label(&r.text).text.is_empty() {
        return Kind::Empty;
    }
    if r.has_submenu {
        Kind::Submenu
    } else {
        Kind::Command
    }
}

/// Item state as shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub disabled: bool,
    pub checked: bool,
    pub default: bool,
    pub radio: bool,
    /// `MFT_MENUBREAK` / `MFT_MENUBARBREAK`: a new column. mdfile ignores it; counted to know.
    pub column_break: bool,
}

pub fn state_of(r: &Raw) -> State {
    State {
        disabled: r.fstate & MFS_DISABLED != 0,
        checked: r.fstate & MFS_CHECKED != 0,
        default: r.fstate & MFS_DEFAULT != 0,
        radio: r.ftype & MFT_RADIOCHECK != 0,
        column_break: r.ftype & (MFT_MENUBREAK | MFT_MENUBARBREAK) != 0,
    }
}

/// The offset `InvokeCommand` and `GetCommandString` take, when `id` belongs to the handlers
/// (`taken` is the low word of `QueryContextMenu`'s result).
pub fn offset_of(id: u32, taken: u32) -> Option<u32> {
    (id >= FIRST_ID && id - FIRST_ID < taken).then(|| id - FIRST_ID)
}

/// An icon read from a menu bitmap, as straight (not premultiplied) RGBA, base64.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Icon {
    pub w: u32,
    pub h: u32,
    /// The bitmap's own bit depth before conversion (`BITMAP::bmBitsPixel`).
    pub src_bpp: u16,
    pub alpha: crate::pixels::Alpha,
    /// Which field it came from: "item" (`hbmpItem`) or "unchecked" (`SetMenuItemBitmaps`).
    pub from: String,
    pub rgba_b64: String,
}

/// A submenu's entries, read after the "about to open" message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Filled {
    /// Entries in the submenu before `WM_INITMENUPOPUP` was sent through `IContextMenu2/3`.
    pub count_before: u32,
    pub count_after: u32,
    /// Which interface carried the message: "3", "2" or "none".
    pub via: String,
    pub ms: f64,
    pub items: Vec<Item>,
}

impl Filled {
    /// Filled late: the handler added (or changed) entries only on `WM_INITMENUPOPUP`.
    pub fn late(&self) -> bool {
        self.count_before != self.count_after
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sub {
    /// Entries the submenu held right after `QueryContextMenu`.
    pub count_at_build: u32,
    /// Filled on demand (the driver's expand); None until then.
    pub filled: Option<Filled>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// Position in its menu (`GetMenuItemInfoW` by position).
    pub pos: u32,
    /// `wID`: what the driver sends back to invoke.
    pub id: u32,
    pub kind: Kind,
    pub label: Label,
    /// `GetCommandString(GCS_VERBW)`, when the handler gives one.
    pub verb: Option<String>,
    pub state: State,
    pub bitmap: BitmapRef,
    pub icon: Option<Icon>,
    /// Why there is no icon although there is a bitmap (a read failure), if any.
    pub icon_error: Option<String>,
    pub sub: Option<Sub>,
}

impl Item {
    /// The item built from the raw values, without verb, icon or submenu contents.
    pub fn from_raw(pos: u32, r: &Raw) -> Item {
        let kind = classify(r);
        let bitmap = match bitmap_ref(r.hbmp_item) {
            BitmapRef::None => match bitmap_ref(r.hbmp_unchecked) {
                BitmapRef::Real => BitmapRef::Real,
                _ => BitmapRef::None,
            },
            b => b,
        };
        Item {
            pos,
            id: r.id,
            kind,
            label: parse_label(&r.text),
            verb: None,
            state: state_of(r),
            bitmap,
            icon: None,
            icon_error: None,
            sub: None,
        }
    }

    pub fn unreadable(pos: u32) -> Item {
        Item {
            pos,
            id: 0,
            kind: Kind::Unreadable,
            label: Label::default(),
            verb: None,
            state: State::default(),
            bitmap: BitmapRef::None,
            icon: None,
            icon_error: None,
            sub: None,
        }
    }
}

/// The whole menu for one selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Menu {
    pub paths: Vec<String>,
    /// `QueryContextMenu`'s result: how many ids the handlers took.
    pub taken: u32,
    pub cmf: u32,
    pub has_cm2: bool,
    pub has_cm3: bool,
    pub items: Vec<Item>,
}

/// The verbs mdfile has its own (undoable) commands for; the shell's entries with these verbs are
/// dropped from the merged part (PLAN §7, step 2).
pub const MDFILE_VERBS: &[&str] = &["open", "cut", "copy", "paste", "delete", "rename", "properties"];

pub fn duplicates_mdfile(verb: Option<&str>) -> bool {
    verb.is_some_and(|v| MDFILE_VERBS.iter().any(|m| m.eq_ignore_ascii_case(v)))
}

/// What the S4 table counts for one menu (recursively, through the submenus that were filled).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    /// All entries, separators excluded.
    pub entries: u32,
    pub separators: u32,
    /// Entries with text mdfile can draw (commands and submenus).
    pub readable: u32,
    pub owner_drawn: u32,
    pub bitmap_only: u32,
    pub empty: u32,
    pub unreadable: u32,
    pub submenus: u32,
    /// Submenus not opened (no expand asked or it failed).
    pub submenus_unread: u32,
    /// Submenus whose entries changed on `WM_INITMENUPOPUP`.
    pub late_filled: u32,
    pub with_verb: u32,
    /// Shell entries mdfile would drop because it has its own verb.
    pub duplicates: u32,
    pub icons: u32,
    /// Entries with `HBMMENU_CALLBACK`: icon drawn by the handler, no pixels.
    pub icon_callbacks: u32,
    pub icon_errors: u32,
}

pub fn count(items: &[Item]) -> Counts {
    let mut c = Counts::default();
    add(items, &mut c);
    c
}

fn add(items: &[Item], c: &mut Counts) {
    for it in items {
        match it.kind {
            Kind::Separator => {
                c.separators += 1;
                continue;
            }
            Kind::Command | Kind::Submenu => c.readable += 1,
            Kind::OwnerDrawn => c.owner_drawn += 1,
            Kind::BitmapOnly => c.bitmap_only += 1,
            Kind::Empty => c.empty += 1,
            Kind::Unreadable => c.unreadable += 1,
        }
        c.entries += 1;
        if it.verb.is_some() {
            c.with_verb += 1;
        }
        if duplicates_mdfile(it.verb.as_deref()) {
            c.duplicates += 1;
        }
        if it.icon.is_some() {
            c.icons += 1;
        }
        if it.bitmap == BitmapRef::Callback {
            c.icon_callbacks += 1;
        }
        if it.icon_error.is_some() {
            c.icon_errors += 1;
        }
        if let Some(sub) = &it.sub {
            c.submenus += 1;
            match &sub.filled {
                Some(f) => {
                    if f.late() {
                        c.late_filled += 1;
                    }
                    add(&f.items, c);
                }
                None => c.submenus_unread += 1,
            }
        }
    }
}

/// The positions of every submenu not yet filled, depth first, each as a path from the root.
pub fn unfilled_paths(items: &[Item], max_depth: usize) -> Vec<Vec<u32>> {
    let mut out = Vec::new();
    walk_unfilled(items, &mut Vec::new(), max_depth, &mut out);
    out
}

fn walk_unfilled(items: &[Item], at: &mut Vec<u32>, max_depth: usize, out: &mut Vec<Vec<u32>>) {
    if at.len() >= max_depth {
        return;
    }
    for it in items {
        if let Some(sub) = &it.sub {
            at.push(it.pos);
            match &sub.filled {
                None => out.push(at.clone()),
                Some(f) => walk_unfilled(&f.items, at, max_depth, out),
            }
            at.pop();
        }
    }
}

/// Put a filled submenu into the tree at `path`. False when the path does not name a submenu.
pub fn insert_filled(items: &mut [Item], path: &[u32], filled: Filled) -> bool {
    let Some((first, rest)) = path.split_first() else { return false };
    let Some(it) = items.iter_mut().find(|i| i.pos == *first) else { return false };
    let Some(sub) = it.sub.as_mut() else { return false };
    if rest.is_empty() {
        sub.filled = Some(filled);
        return true;
    }
    match sub.filled.as_mut() {
        Some(f) => insert_filled(&mut f.items, rest, filled),
        None => false,
    }
}

/// Find an entry by id anywhere in the tree (ids are unique within one `QueryContextMenu`).
pub fn find_id(items: &[Item], id: u32) -> Option<&Item> {
    for it in items {
        if it.id == id && it.sub.is_none() && it.kind != Kind::Separator {
            return Some(it);
        }
        if let Some(f) = it.sub.as_ref().and_then(|s| s.filled.as_ref()) {
            if let Some(found) = find_id(&f.items, id) {
                return Some(found);
            }
        }
    }
    None
}

/// Find a command by verb (case-insensitive) or, failing that, by its label text.
pub fn find_command<'a>(items: &'a [Item], verb: Option<&str>, label: Option<&str>) -> Option<&'a Item> {
    for it in items {
        let is_cmd = it.sub.is_none() && it.kind != Kind::Separator;
        if is_cmd {
            if let (Some(v), Some(iv)) = (verb, it.verb.as_deref()) {
                if v.eq_ignore_ascii_case(iv) {
                    return Some(it);
                }
            }
            if let Some(l) = label {
                if l.eq_ignore_ascii_case(&it.label.text) {
                    return Some(it);
                }
            }
        }
        if let Some(f) = it.sub.as_ref().and_then(|s| s.filled.as_ref()) {
            if let Some(found) = find_command(&f.items, verb, label) {
                return Some(found);
            }
        }
    }
    None
}

/// The tree as indented text, one entry per line.
pub fn render(items: &[Item]) -> String {
    let mut s = String::new();
    render_into(items, 0, &mut s);
    s
}

fn render_into(items: &[Item], depth: usize, s: &mut String) {
    use std::fmt::Write;
    for it in items {
        let pad = "  ".repeat(depth + 1);
        if it.kind == Kind::Separator {
            let _ = writeln!(s, "{pad}──────");
            continue;
        }
        let name = match it.kind {
            Kind::OwnerDrawn if it.label.text.is_empty() => "<owner-drawn>".to_string(),
            Kind::OwnerDrawn => format!("<owner-drawn> {}", it.label.text),
            Kind::BitmapOnly => "<bitmap only>".to_string(),
            Kind::Empty => "<no text>".to_string(),
            Kind::Unreadable => "<unreadable>".to_string(),
            _ => it.label.text.clone(),
        };
        if it.sub.is_some() {
            // a submenu's wID means nothing to mdfile: its entries are what is invoked
            let _ = write!(s, "{pad}[   -] {name}");
        } else {
            let _ = write!(s, "{pad}[{:>4}] {name}", it.id);
        }
        if it.sub.is_some() {
            s.push_str(" ▸");
        }
        if let Some(a) = &it.label.accel {
            let _ = write!(s, "  ({a})");
        }
        if let Some(v) = &it.verb {
            let _ = write!(s, "  verb={v}");
            if duplicates_mdfile(Some(v)) {
                s.push_str(" (dup)");
            }
        }
        let st = it.state;
        for (on, tag) in [
            (st.default, "default"),
            (st.disabled, "disabled"),
            (st.checked, "checked"),
            (st.radio, "radio"),
            (st.column_break, "column-break"),
        ] {
            if on {
                let _ = write!(s, "  {tag}");
            }
        }
        match (&it.icon, it.bitmap) {
            (Some(i), _) => {
                let _ = write!(s, "  icon {}x{} {}bpp {:?}", i.w, i.h, i.src_bpp, i.alpha);
            }
            (None, BitmapRef::Callback) => s.push_str("  icon=callback"),
            (None, BitmapRef::System(n)) => {
                let _ = write!(s, "  icon=system({n})");
            }
            (None, BitmapRef::Real) => {
                let _ = write!(s, "  icon=unread({})", it.icon_error.as_deref().unwrap_or("?"));
            }
            (None, BitmapRef::None) => {}
        }
        if let Some(sub) = &it.sub {
            match &sub.filled {
                None => {
                    let _ = write!(s, "  [{} at build, not opened]", sub.count_at_build);
                }
                Some(f) => {
                    let late = if f.late() { " LATE" } else { "" };
                    let _ = write!(s, "  [{} → {} via IContextMenu{} in {:.0} ms{late}]", f.count_before, f.count_after, f.via, f.ms);
                }
            }
        }
        s.push('\n');
        if let Some(f) = it.sub.as_ref().and_then(|x| x.filled.as_ref()) {
            render_into(&f.items, depth + 1, s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(text: &str) -> Raw {
        Raw {
            text: text.into(),
            id: 5,
            ..Raw::default()
        }
    }

    #[test]
    fn labels_lose_ampersands_and_keep_mnemonic_and_accelerator() {
        assert_eq!(
            parse_label("&Open"),
            Label {
                text: "Open".into(),
                mnemonic: Some('O'),
                accel: None
            }
        );
        assert_eq!(
            parse_label("Open &with\tCtrl+W"),
            Label {
                text: "Open with".into(),
                mnemonic: Some('W'),
                accel: Some("Ctrl+W".into())
            }
        );
        assert_eq!(parse_label("Tom && Jerry").text, "Tom & Jerry");
        assert_eq!(parse_label("Tom && Jerry").mnemonic, None);
        assert_eq!(parse_label("Trailing&").text, "Trailing");
        assert_eq!(parse_label("Tab only\t").accel, None);
        assert_eq!(parse_label("  Scan with Microsoft Defender...  ").text, "Scan with Microsoft Defender...");
    }

    #[test]
    fn kinds_follow_the_type_bits_first() {
        assert_eq!(classify(&Raw { ftype: MFT_SEPARATOR, ..raw("") }), Kind::Separator);
        assert_eq!(
            classify(&Raw {
                ftype: MFT_OWNERDRAW,
                ..raw("has text anyway")
            }),
            Kind::OwnerDrawn
        );
        assert_eq!(classify(&Raw { ftype: MFT_BITMAP, ..raw("") }), Kind::BitmapOnly);
        assert_eq!(classify(&raw("")), Kind::Empty);
        assert_eq!(classify(&raw("&")), Kind::Empty);
        assert_eq!(classify(&raw("Open")), Kind::Command);
        assert_eq!(classify(&Raw { has_submenu: true, ..raw("Send to") }), Kind::Submenu);
        assert_eq!(
            classify(&Raw {
                has_submenu: true,
                ftype: MFT_OWNERDRAW,
                ..raw("")
            }),
            Kind::OwnerDrawn
        );
        assert!(Kind::Command.mergeable() && Kind::Separator.mergeable() && !Kind::OwnerDrawn.mergeable());
    }

    #[test]
    fn states_and_special_bitmaps() {
        let s = state_of(&Raw {
            fstate: MFS_DEFAULT | MFS_CHECKED | 0x2,
            ftype: MFT_RADIOCHECK | MFT_MENUBREAK,
            ..raw("x")
        });
        assert!(s.default && s.checked && s.disabled && s.radio && s.column_break);
        assert_eq!(state_of(&raw("x")), State::default());
        assert_eq!(bitmap_ref(0), BitmapRef::None);
        assert_eq!(bitmap_ref(-1), BitmapRef::Callback);
        assert_eq!(bitmap_ref(1), BitmapRef::System(1));
        assert_eq!(bitmap_ref(11), BitmapRef::System(11));
        assert_eq!(bitmap_ref(0x1234_0000), BitmapRef::Real);
        // a checkmark bitmap counts when hbmpItem has none
        let it = Item::from_raw(
            0,
            &Raw {
                hbmp_unchecked: 0x5000,
                ..raw("7-Zip")
            },
        );
        assert_eq!(it.bitmap, BitmapRef::Real);
        let it = Item::from_raw(
            0,
            &Raw {
                hbmp_item: -1,
                hbmp_unchecked: 0x5000,
                ..raw("x")
            },
        );
        assert_eq!(it.bitmap, BitmapRef::Callback);
    }

    #[test]
    fn offsets_belong_to_the_handlers_only() {
        assert_eq!(offset_of(1, 10), Some(0));
        assert_eq!(offset_of(10, 10), Some(9));
        assert_eq!(offset_of(11, 10), None);
        assert_eq!(offset_of(0, 10), None);
        assert_eq!(offset_of(5, 0), None);
    }

    fn cmd(pos: u32, id: u32, text: &str, verb: Option<&str>) -> Item {
        let mut it = Item::from_raw(pos, &Raw { id, ..raw(text) });
        it.verb = verb.map(String::from);
        it
    }

    fn sub(pos: u32, text: &str, at_build: u32, filled: Option<Filled>) -> Item {
        let mut it = Item::from_raw(pos, &Raw { has_submenu: true, ..raw(text) });
        it.sub = Some(Sub { count_at_build: at_build, filled });
        it
    }

    fn sample() -> Vec<Item> {
        let sep = Item::from_raw(1, &Raw { ftype: MFT_SEPARATOR, ..raw("") });
        let od = Item::from_raw(
            3,
            &Raw {
                ftype: MFT_OWNERDRAW,
                id: 30,
                ..raw("")
            },
        );
        let mut cb = cmd(4, 40, "Scan", Some("scan"));
        cb.bitmap = BitmapRef::Callback;
        let inner = Filled {
            count_before: 0,
            count_after: 2,
            via: "3".into(),
            ms: 4.0,
            items: vec![cmd(0, 50, "Extract here", Some("extract")), cmd(1, 51, "Delete", Some("delete"))],
        };
        vec![cmd(0, 1, "&Open", Some("open")), sep, sub(2, "7-Zip", 0, Some(inner)), od, cb, sub(5, "Send to", 0, None)]
    }

    #[test]
    fn counts_go_through_filled_submenus() {
        let c = count(&sample());
        assert_eq!(c.entries, 7, "open, 7-zip, owner-drawn, scan, send to, and the two inside 7-zip");
        assert_eq!(c.separators, 1);
        assert_eq!(c.readable, 6);
        assert_eq!(c.owner_drawn, 1);
        assert_eq!(c.submenus, 2);
        assert_eq!(c.submenus_unread, 1);
        assert_eq!(c.late_filled, 1);
        assert_eq!(c.with_verb, 4);
        assert_eq!(c.duplicates, 2, "open, and delete inside 7-zip");
        assert_eq!(c.icon_callbacks, 1);
    }

    #[test]
    fn unfilled_submenus_are_found_and_filled_by_path() {
        let mut items = sample();
        assert_eq!(unfilled_paths(&items, 4), vec![vec![5]]);
        assert!(unfilled_paths(&items, 0).is_empty());
        let f = Filled {
            count_before: 0,
            count_after: 1,
            via: "3".into(),
            ms: 1.0,
            items: vec![sub(0, "Deeper", 0, None)],
        };
        assert!(insert_filled(&mut items, &[5], f));
        assert_eq!(unfilled_paths(&items, 4), vec![vec![5, 0]]);
        assert_eq!(unfilled_paths(&items, 1), Vec::<Vec<u32>>::new());
        assert!(
            !insert_filled(
                &mut items,
                &[0],
                Filled {
                    count_before: 0,
                    count_after: 0,
                    via: "none".into(),
                    ms: 0.0,
                    items: vec![]
                }
            ),
            "not a submenu"
        );
        assert!(!insert_filled(
            &mut items,
            &[9],
            Filled {
                count_before: 0,
                count_after: 0,
                via: "none".into(),
                ms: 0.0,
                items: vec![]
            }
        ));
        assert!(!insert_filled(
            &mut items,
            &[],
            Filled {
                count_before: 0,
                count_after: 0,
                via: "none".into(),
                ms: 0.0,
                items: vec![]
            }
        ));
    }

    #[test]
    fn commands_are_found_by_id_verb_or_label() {
        let items = sample();
        assert_eq!(find_id(&items, 51).map(|i| i.label.text.as_str()), Some("Delete"));
        assert!(find_id(&items, 999).is_none());
        assert_eq!(find_command(&items, Some("EXTRACT"), None).map(|i| i.id), Some(50));
        assert_eq!(find_command(&items, None, Some("open")).map(|i| i.id), Some(1));
        assert!(find_command(&items, Some("nope"), Some("Send to")).is_none(), "a submenu is not a command");
    }

    #[test]
    fn rendering_shows_what_was_read() {
        let r = render(&sample());
        assert!(r.contains("[   1] Open  verb=open (dup)\n"), "{r}");
        assert!(r.contains("<owner-drawn>"));
        assert!(r.contains("icon=callback"));
        assert!(r.contains("7-Zip ▸  [0 → 2 via IContextMenu3 in 4 ms LATE]"), "{r}");
        assert!(r.contains("    [  50] Extract here"), "submenu entries are indented: {r}");
        assert!(r.contains("[0 at build, not opened]"));
        assert!(r.contains("──────"));
    }

    #[test]
    fn trees_survive_json() {
        let m = Menu {
            paths: vec![r"C:\a.txt".into()],
            taken: 40,
            cmf: 0,
            has_cm2: true,
            has_cm3: true,
            items: sample(),
        };
        let back: Menu = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(back, m);
    }
}
