//! The drag source's threshold: a press on a row starts a drag only once the pointer has moved
//! `THRESHOLD` px from where it went down; released before that it is a click. (The toolkit's
//! `dnd::Drag` is the real model; this one is the smallest that shows the hand-over to
//! `DoDragDrop`, which swallows the release, so the press must be given up by hand afterwards.)

/// Logical px, about Windows' `SM_CXDRAG`.
pub const THRESHOLD: f32 = 4.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Source {
    #[default]
    Idle,
    Pressed {
        x: f32,
        y: f32,
        row: usize,
    },
    /// `DoDragDrop` has the pointer; nothing here is told of its moves.
    Dragging {
        row: usize,
    },
}

/// What a move or a release came to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Nothing,
    /// Start the drag of this row now (call `DoDragDrop`).
    Start(usize),
    /// A release without a drag: a click on this row.
    Click(usize),
}

impl Source {
    pub fn press(&mut self, x: f32, y: f32, row: usize) {
        *self = Source::Pressed { x, y, row };
    }

    pub fn moved(&mut self, x: f32, y: f32) -> Step {
        match *self {
            Source::Pressed { x: x0, y: y0, row }
                if (x - x0).abs() >= THRESHOLD || (y - y0).abs() >= THRESHOLD =>
            {
                *self = Source::Dragging { row };
                Step::Start(row)
            }
            _ => Step::Nothing,
        }
    }

    pub fn release(&mut self) -> Step {
        let step = match *self {
            Source::Pressed { row, .. } => Step::Click(row),
            _ => Step::Nothing,
        };
        *self = Source::Idle;
        step
    }

    /// `DoDragDrop` returned (dropped, cancelled or failed), or the window lost the pointer.
    pub fn finished(&mut self) {
        *self = Source::Idle;
    }

    pub fn is_dragging(&self) -> bool {
        matches!(self, Source::Dragging { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_move_is_not_a_drag() {
        let mut s = Source::default();
        s.press(100.0, 100.0, 2);
        assert_eq!(s.moved(102.0, 101.0), Step::Nothing);
        assert_eq!(s.release(), Step::Click(2));
        assert_eq!(s, Source::Idle);
    }

    #[test]
    fn a_far_move_starts_once() {
        let mut s = Source::default();
        s.press(100.0, 100.0, 1);
        assert_eq!(s.moved(100.0, 104.0), Step::Start(1));
        assert!(s.is_dragging());
        assert_eq!(s.moved(200.0, 200.0), Step::Nothing);
        assert_eq!(s.release(), Step::Nothing);
    }

    #[test]
    fn moves_and_releases_with_no_press_do_nothing() {
        let mut s = Source::default();
        assert_eq!(s.moved(1.0, 1.0), Step::Nothing);
        assert_eq!(s.release(), Step::Nothing);
    }

    #[test]
    fn finished_gives_the_press_up() {
        let mut s = Source::default();
        s.press(0.0, 0.0, 0);
        assert_eq!(s.moved(10.0, 0.0), Step::Start(0));
        s.finished();
        assert_eq!(s, Source::Idle);
        // The release was swallowed by the drag loop: a later move does not restart it.
        assert_eq!(s.moved(50.0, 50.0), Step::Nothing);
    }
}
