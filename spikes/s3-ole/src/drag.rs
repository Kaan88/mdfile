//! The drop target's state across OLE's four calls (`DragEnter`, `DragOver`, `DragLeave`,
//! `Drop`): the row under the pointer, the effect the cursor shows, and which rows have to be
//! drawn again after each call. Plain numbers in and out; the Windows code turns OLE's
//! arguments into these and the answer back.

use crate::effect::{self, Keys};
use crate::rows::RowList;

/// What the target shows now: the row lit and the effect its label names.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lit {
    pub row: usize,
    pub effect: u32,
}

/// The rows whose look changed with a call: draw them again. At most two (the one lit before
/// and the one lit now).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Dirty([Option<usize>; 2]);

impl Dirty {
    pub fn rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().flatten().copied()
    }

    pub fn is_empty(&self) -> bool {
        self.0 == [None, None]
    }

    fn between(before: Option<Lit>, after: Option<Lit>) -> Dirty {
        if before == after {
            return Dirty::default();
        }
        let a = before.map(|l| l.row);
        let b = after.map(|l| l.row);
        Dirty([a, if b == a { None } else { b }])
    }
}

/// A drop that happened: onto `row`, or onto the list's empty space (`None`, "this folder").
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dropped {
    pub row: Option<usize>,
    pub effect: u32,
}

/// The drop target of one window.
#[derive(Debug, Default, PartialEq)]
pub struct DropState {
    /// A drag with files is over the window (set by `enter`, kept by `over`, ended by `leave`
    /// and `finish`).
    files: bool,
    row: Option<usize>,
    effect: u32,
    /// Where the pointer was at the last call, logical px.
    at: (f32, f32),
}

impl DropState {
    pub fn lit(&self) -> Option<Lit> {
        match (self.files, self.row) {
            (true, Some(row)) if self.effect != effect::NONE => Some(Lit {
                row,
                effect: self.effect,
            }),
            _ => None,
        }
    }

    pub fn active(&self) -> bool {
        self.files
    }

    pub fn at(&self) -> (f32, f32) {
        self.at
    }

    /// `DragEnter`. `has_files` is whether the data object offers `CF_HDROP`; without it the
    /// effect is `NONE` and nothing lights. Returns the effect to write to `pdwEffect`.
    pub fn enter(
        &mut self,
        list: &RowList,
        at: (f32, f32),
        keys: Keys,
        allowed: u32,
        has_files: bool,
        default: u32,
    ) -> (u32, Dirty) {
        let before = self.lit();
        self.files = has_files;
        let e = self.update(list, at, keys, allowed, default);
        (e, Dirty::between(before, self.lit()))
    }

    /// `DragOver` (also when only a key changed: OLE calls it about every 50 ms and on a key).
    pub fn over(
        &mut self,
        list: &RowList,
        at: (f32, f32),
        keys: Keys,
        allowed: u32,
        default: u32,
    ) -> (u32, Dirty) {
        let before = self.lit();
        let e = self.update(list, at, keys, allowed, default);
        (e, Dirty::between(before, self.lit()))
    }

    /// `DragLeave`: the pointer left the window, or the drag was cancelled.
    pub fn leave(&mut self) -> Dirty {
        let before = self.lit();
        *self = DropState::default();
        Dirty::between(before, None)
    }

    /// `Drop`: the drag ended over the window. `None` when it carried no files or the effect is
    /// `NONE`. The state is idle afterwards either way.
    pub fn finish(
        &mut self,
        list: &RowList,
        at: (f32, f32),
        keys: Keys,
        allowed: u32,
        default: u32,
    ) -> (Option<Dropped>, Dirty) {
        let before = self.lit();
        let e = self.update(list, at, keys, allowed, default);
        let dropped = (self.files && e != effect::NONE).then_some(Dropped {
            row: self.row,
            effect: e,
        });
        *self = DropState::default();
        (dropped, Dirty::between(before, None))
    }

    fn update(
        &mut self,
        list: &RowList,
        at: (f32, f32),
        keys: Keys,
        allowed: u32,
        default: u32,
    ) -> u32 {
        self.at = at;
        self.row = list.row_at(at.0, at.1);
        self.effect = if self.files {
            effect::choose(keys, allowed, default)
        } else {
            effect::NONE
        };
        self.effect
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effect::{COPY, LINK, MOVE, NONE};

    const L: RowList = RowList {
        x: 0.0,
        top: 0.0,
        w: 100.0,
        row_h: 10.0,
        count: 4,
    };
    const K: Keys = Keys {
        ctrl: false,
        shift: false,
        alt: false,
    };
    const ALL: u32 = COPY | MOVE | LINK;

    fn rows(d: Dirty) -> Vec<usize> {
        d.rows().collect()
    }

    #[test]
    fn enter_over_a_row_lights_it() {
        let mut s = DropState::default();
        let (e, d) = s.enter(&L, (5.0, 15.0), K, ALL, true, COPY);
        assert_eq!(e, COPY);
        assert_eq!(rows(d), vec![1]);
        assert_eq!(s.lit(), Some(Lit { row: 1, effect: COPY }));
        assert!(s.active());
    }

    #[test]
    fn moving_inside_a_row_repaints_nothing() {
        let mut s = DropState::default();
        s.enter(&L, (5.0, 15.0), K, ALL, true, COPY);
        let (_, d) = s.over(&L, (50.0, 18.0), K, ALL, COPY);
        assert!(d.is_empty());
        assert_eq!(s.at(), (50.0, 18.0));
    }

    #[test]
    fn moving_to_another_row_repaints_both() {
        let mut s = DropState::default();
        s.enter(&L, (5.0, 15.0), K, ALL, true, COPY);
        let (_, d) = s.over(&L, (5.0, 25.0), K, ALL, COPY);
        assert_eq!(rows(d), vec![1, 2]);
    }

    #[test]
    fn a_key_that_changes_the_effect_repaints_the_row() {
        let mut s = DropState::default();
        s.enter(&L, (5.0, 15.0), K, ALL, true, MOVE);
        let ctrl = Keys { ctrl: true, ..K };
        let (e, d) = s.over(&L, (5.0, 15.0), ctrl, ALL, MOVE);
        assert_eq!(e, COPY);
        assert_eq!(rows(d), vec![1]);
        assert_eq!(s.lit(), Some(Lit { row: 1, effect: COPY }));
    }

    #[test]
    fn leaving_the_list_unlights() {
        let mut s = DropState::default();
        s.enter(&L, (5.0, 15.0), K, ALL, true, COPY);
        let (e, d) = s.over(&L, (5.0, 95.0), K, ALL, COPY);
        assert_eq!(e, COPY); // the empty space is a drop onto the folder
        assert_eq!(rows(d), vec![1]);
        assert_eq!(s.lit(), None);
        assert!(s.active());
    }

    #[test]
    fn dragleave_ends_it() {
        let mut s = DropState::default();
        s.enter(&L, (5.0, 15.0), K, ALL, true, COPY);
        assert_eq!(rows(s.leave()), vec![1]);
        assert!(!s.active());
        assert!(s.leave().is_empty());
    }

    #[test]
    fn something_that_is_not_files_gets_no_effect_and_no_light() {
        let mut s = DropState::default();
        let (e, d) = s.enter(&L, (5.0, 15.0), K, ALL, false, COPY);
        assert_eq!(e, NONE);
        assert!(d.is_empty());
        assert_eq!(s.lit(), None);
        let (dropped, _) = s.finish(&L, (5.0, 15.0), K, ALL, COPY);
        assert_eq!(dropped, None);
    }

    #[test]
    fn a_source_that_allows_nothing_lights_nothing() {
        let mut s = DropState::default();
        let (e, d) = s.enter(&L, (5.0, 15.0), K, NONE, true, COPY);
        assert_eq!(e, NONE);
        assert!(d.is_empty());
    }

    #[test]
    fn drop_on_a_row_and_on_the_space() {
        let mut s = DropState::default();
        s.enter(&L, (5.0, 15.0), K, ALL, true, COPY);
        let (dropped, d) = s.finish(&L, (5.0, 35.0), K, MOVE, MOVE);
        assert_eq!(dropped, Some(Dropped { row: Some(3), effect: MOVE }));
        assert_eq!(rows(d), vec![1]);
        assert!(!s.active());

        s.enter(&L, (5.0, 15.0), K, ALL, true, COPY);
        let (dropped, _) = s.finish(&L, (5.0, 90.0), K, ALL, COPY);
        assert_eq!(dropped, Some(Dropped { row: None, effect: COPY }));
    }

    #[test]
    fn a_drop_with_effect_none_is_refused() {
        let mut s = DropState::default();
        s.enter(&L, (5.0, 15.0), K, COPY, true, COPY);
        let shift = Keys { shift: true, ..K };
        let (dropped, _) = s.finish(&L, (5.0, 15.0), shift, COPY, COPY);
        assert_eq!(dropped, None);
        assert!(!s.active());
    }
}
