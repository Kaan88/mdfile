//! The list of rows the spike shows, and the hit test from a point. Logical px, from the
//! window's top-left. The drop target uses it for the row under the pointer; the drag source
//! uses it for the row pressed.

/// A rectangle in logical px (the toolkit's `Rect` is made from it where it draws).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

/// `count` rows of height `row_h`, stacked from `top`, `x` to `x + w`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowList {
    pub x: f32,
    pub top: f32,
    pub w: f32,
    pub row_h: f32,
    pub count: usize,
}

impl RowList {
    /// The row under the point, `None` outside the list or in the gap below the last row.
    pub fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        if !(x >= self.x && x < self.x + self.w && y >= self.top) || !(self.row_h > 0.0) {
            return None;
        }
        let i = ((y - self.top) / self.row_h) as usize;
        (i < self.count).then_some(i)
    }

    /// Row `i`'s rectangle (also for an `i` past the end: the place it would have).
    pub fn rect(&self, i: usize) -> RectF {
        RectF {
            x: self.x,
            y: self.top + self.row_h * i as f32,
            w: self.w,
            h: self.row_h,
        }
    }

    /// The whole list's rectangle.
    pub fn area(&self) -> RectF {
        RectF {
            x: self.x,
            y: self.top,
            w: self.w,
            h: self.row_h * self.count as f32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: RowList = RowList {
        x: 10.0,
        top: 40.0,
        w: 200.0,
        row_h: 20.0,
        count: 5,
    };

    #[test]
    fn finds_the_row() {
        assert_eq!(L.row_at(10.0, 40.0), Some(0));
        assert_eq!(L.row_at(50.0, 59.9), Some(0));
        assert_eq!(L.row_at(50.0, 60.0), Some(1));
        assert_eq!(L.row_at(209.9, 139.9), Some(4));
    }

    #[test]
    fn outside_is_none() {
        assert_eq!(L.row_at(9.9, 50.0), None);
        assert_eq!(L.row_at(210.0, 50.0), None);
        assert_eq!(L.row_at(50.0, 39.9), None);
        assert_eq!(L.row_at(50.0, 140.0), None);
        assert_eq!(L.row_at(f32::NAN, 50.0), None);
    }

    #[test]
    fn a_degenerate_list_has_no_rows() {
        let l = RowList { row_h: 0.0, ..L };
        assert_eq!(l.row_at(50.0, 50.0), None);
        let l = RowList { count: 0, ..L };
        assert_eq!(l.row_at(50.0, 50.0), None);
    }

    #[test]
    fn rect_and_hit_agree() {
        for i in 0..L.count {
            let r = L.rect(i);
            assert_eq!(L.row_at(r.x + 1.0, r.y + 1.0), Some(i));
            assert!(r.contains(r.x, r.y));
            assert!(!r.contains(r.x, r.y + r.h));
        }
        assert_eq!(L.area().h, 100.0);
    }
}
