//! The same lazy lookup for a cursor, scroll anchor or any selected row.
//! Hold old buffers only until the consumer has applied the update.

use super::*;

#[derive(Clone)]
pub enum Snapshot {
    Prepared(CompactListing),
    #[cfg(test)]
    Fixture(std::sync::Arc<mdshared_app::dirlist::Listing>),
}

impl Snapshot {
    #[cfg(test)]
    pub(crate) fn fixture(entries: Vec<mdshared_app::dirlist::Entry>, view: &CompactView) -> Self {
        let mut rows = mdshared_app::dirlist::Listing::new();
        rows.set_sort(view.sort);
        rows.set_show_hidden(view.show_hidden);
        rows.set_filter(&view.filter);
        rows.set_entries(entries);
        Self::Fixture(rows.into())
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Prepared(rows) => rows.len(),
            #[cfg(test)]
            Self::Fixture(rows) => rows.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn total(&self) -> usize {
        match self {
            Self::Prepared(rows) => rows.total(),
            #[cfg(test)]
            Self::Fixture(rows) => rows.all().len(),
        }
    }

    pub fn entry(&self, row: usize) -> Option<CompactEntry<'_>> {
        match self {
            Self::Prepared(rows) => rows.entry(row),
            #[cfg(test)]
            Self::Fixture(rows) => rows.entry(row).map(borrow_entry),
        }
    }

    pub fn row_of(&self, path: &Path) -> Option<usize> {
        match self {
            Self::Prepared(rows) => rows.row_of(path),
            #[cfg(test)]
            Self::Fixture(rows) => rows.row_of(path),
        }
    }

    pub fn path_at(&self, row: usize) -> Option<PathBuf> {
        match self {
            Self::Prepared(rows) => rows.path_at(row),
            #[cfg(test)]
            Self::Fixture(rows) => rows.path_at(row).map(Path::to_owned),
        }
    }
}

#[cfg(test)]
fn borrow_entry(entry: &mdshared_app::dirlist::Entry) -> CompactEntry<'_> {
    use mdshared_app::dirlist::{Attributes, ReparseKind};
    CompactEntry {
        name: std::ffi::OsStr::new(&entry.name),
        kind: entry.kind,
        size: entry.size,
        modified: entry.modified,
        created: entry.created,
        attributes: Attributes {
            hidden: entry.hidden,
            system: false,
            read_only: false,
            offline: false,
            placeholder: false,
            reparse: ReparseKind::None,
        },
    }
}

#[derive(Default)]
pub(super) struct StreamBuffer {
    pub parts: CompactBatches,
    #[cfg(test)]
    pub fixture: Vec<mdshared_app::dirlist::Entry>,
}

impl StreamBuffer {
    pub fn len(&self) -> usize {
        #[cfg(test)]
        if !self.fixture.is_empty() {
            return self.fixture.len();
        }
        self.parts.len()
    }

    pub fn entry(&self, row: usize) -> Option<CompactEntry<'_>> {
        #[cfg(test)]
        if !self.fixture.is_empty() {
            return self.fixture.get(row).map(borrow_entry);
        }
        self.parts.entry(row)
    }

    pub fn path_at(&self, row: usize) -> Option<PathBuf> {
        #[cfg(test)]
        if !self.fixture.is_empty() {
            return self.fixture.get(row).map(|e| e.path.clone());
        }
        self.parts.path_at(row)
    }
}

enum Source {
    Committed(Snapshot),
    Stream(StreamBuffer),
}

/// Lazy exact-name remap. Apply `get` separately to cursor, Shift anchor and
/// top row. `mapping` can also be passed to `Selection::remap`. A large range
/// must be mapped on a worker, not enumerated in the window callback.
pub struct Remap {
    source: Source,
    next: Snapshot,
}

impl Remap {
    pub(super) fn committed(old: Snapshot, next: &Snapshot) -> Self {
        Self {
            source: Source::Committed(old),
            next: next.clone(),
        }
    }

    pub(super) fn provisional(old: StreamBuffer, next: &Snapshot) -> Self {
        Self {
            source: Source::Stream(old),
            next: next.clone(),
        }
    }

    pub fn len(&self) -> usize {
        match &self.source {
            Source::Committed(old) => old.len(),
            Source::Stream(old) => old.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, row: usize) -> Option<usize> {
        match (&self.source, &self.next) {
            (Source::Committed(Snapshot::Prepared(old)), Snapshot::Prepared(next)) => {
                next.mapping_from(old)(row)
            }
            (Source::Stream(old), Snapshot::Prepared(next)) => old.parts.mapping_to(next)(row),
            #[cfg(test)]
            (source, next) => next.row_of(&match source {
                Source::Stream(old) => old.path_at(row)?,
                Source::Committed(old) => old.path_at(row)?,
            }),
        }
    }

    pub fn mapping(&self) -> impl Fn(usize) -> Option<usize> + '_ {
        |row| self.get(row)
    }
}

impl std::fmt::Debug for Remap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Remap")
            .field("old_rows", &self.len())
            .finish_non_exhaustive()
    }
}
