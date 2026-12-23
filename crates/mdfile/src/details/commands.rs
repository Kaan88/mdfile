//! Changes the command palette asks for by name. The caller has checked that the rows are
//! committed, so none of these queue.
use super::*;

impl Details {
    pub fn select_all(&mut self) {
        let count = self.rows.count;
        self.selected.edit().select_all(count);
        self.chose_rows();
    }

    pub fn select_none(&mut self) {
        self.selected.edit().clear();
        self.chose_rows();
    }

    /// The cursor and the Shift anchor stay where they were.
    pub fn invert_selection(&mut self) {
        let old = self.selected.edit();
        let rest = (0..self.rows.count).filter(|&i| !old.contains(i));
        let mut next = old.clone();
        next.set_band(rest, None, false);
        if let Some(cursor) = old.cursor() {
            next.set_cursor(cursor);
        }
        *old = next;
        self.chose_rows();
    }

    fn chose_rows(&mut self) {
        self.drop_status_rows();
        self.typeahead.reset();
        self.focus_rows();
        self.claim_rows();
    }

    /// Every column back to its default, as a double-click on each edge does.
    pub fn reset_widths(&mut self) {
        self.cancel();
        self.table = widths::table(self.skin);
        for k in 0..SORT.len() {
            self.widths.save(&self.table, k);
        }
    }
}
