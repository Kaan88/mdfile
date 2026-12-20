//! The drop effect: what the pointer says a drop will do, from the keys held, what the source
//! allows, and the default for this target (PLAN §3.7: the same volume moves, another copies;
//! Ctrl copies, Shift moves, Alt makes a shortcut).
//!
//! The values are OLE's `DROPEFFECT_*` and the key bits OLE's `MK_*`, as plain numbers, so the
//! Windows code passes them straight through.

pub const NONE: u32 = 0;
pub const COPY: u32 = 1;
pub const MOVE: u32 = 2;
pub const LINK: u32 = 4;

const MK_SHIFT: u32 = 0x04;
const MK_CONTROL: u32 = 0x08;
const MK_ALT: u32 = 0x20;

/// The modifier keys of OLE's `grfKeyState`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Keys {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Keys {
    pub fn from_mk(grf: u32) -> Keys {
        Keys {
            ctrl: grf & MK_CONTROL != 0,
            shift: grf & MK_SHIFT != 0,
            alt: grf & MK_ALT != 0,
        }
    }
}

/// The effect of a drop now. `allowed` is the source's set (`pdwEffect` on entry), `default` the
/// effect with no key held. A key held for an effect the source does not allow gives `NONE`
/// (the cursor says so); a default the source does not allow (or that is not one effect) gives
/// the first the source does, in the order copy, move, link.
pub fn choose(keys: Keys, allowed: u32, default: u32) -> u32 {
    let asked = match (keys.ctrl, keys.shift, keys.alt) {
        // Explorer's own: Ctrl+Shift is a shortcut, as is Alt.
        (true, true, _) | (_, _, true) => Some(LINK),
        (true, false, false) => Some(COPY),
        (false, true, false) => Some(MOVE),
        (false, false, false) => None,
    };
    match asked {
        Some(e) if allowed & e != 0 => e,
        Some(_) => NONE,
        None if default.count_ones() == 1 && allowed & default != 0 => default,
        None => [COPY, MOVE, LINK]
            .into_iter()
            .find(|e| allowed & e != 0)
            .unwrap_or(NONE),
    }
}

/// The cursor's words for an effect (the label the row shows while it is lit).
pub fn label(effect: u32) -> &'static str {
    match effect {
        COPY => "Copy",
        MOVE => "Move",
        LINK => "Link",
        _ => "No drop",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: u32 = COPY | MOVE | LINK;

    #[test]
    fn mk_bits() {
        assert_eq!(Keys::from_mk(0), Keys::default());
        let k = Keys::from_mk(MK_CONTROL | MK_SHIFT | 0x01);
        assert!(k.ctrl && k.shift && !k.alt);
        assert!(Keys::from_mk(MK_ALT).alt);
    }

    #[test]
    fn no_key_takes_the_default() {
        assert_eq!(choose(Keys::default(), ALL, MOVE), MOVE);
        assert_eq!(choose(Keys::default(), ALL, COPY), COPY);
    }

    #[test]
    fn keys_override_the_default() {
        let ctrl = Keys { ctrl: true, ..Keys::default() };
        let shift = Keys { shift: true, ..Keys::default() };
        let alt = Keys { alt: true, ..Keys::default() };
        let both = Keys { ctrl: true, shift: true, alt: false };
        assert_eq!(choose(ctrl, ALL, MOVE), COPY);
        assert_eq!(choose(shift, ALL, COPY), MOVE);
        assert_eq!(choose(alt, ALL, COPY), LINK);
        assert_eq!(choose(both, ALL, COPY), LINK);
    }

    #[test]
    fn a_key_for_an_effect_the_source_forbids_is_none() {
        assert_eq!(choose(Keys { shift: true, ..Keys::default() }, COPY, COPY), NONE);
        assert_eq!(choose(Keys { alt: true, ..Keys::default() }, COPY | MOVE, COPY), NONE);
    }

    #[test]
    fn a_default_the_source_forbids_falls_back() {
        assert_eq!(choose(Keys::default(), COPY, MOVE), COPY);
        assert_eq!(choose(Keys::default(), MOVE | LINK, COPY), MOVE);
        assert_eq!(choose(Keys::default(), LINK, MOVE), LINK);
        assert_eq!(choose(Keys::default(), NONE, MOVE), NONE);
    }

    #[test]
    fn a_default_of_several_bits_is_not_trusted() {
        assert_eq!(choose(Keys::default(), ALL, COPY | MOVE), COPY);
    }

    #[test]
    fn labels() {
        assert_eq!(label(MOVE), "Move");
        assert_eq!(label(NONE), "No drop");
    }
}
