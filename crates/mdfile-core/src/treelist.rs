//! A flat Tree view over borrowed, independently sorted directory listings.
//!
//! The caller owns expansion intent and listing lifetimes. To collapse a folder,
//! omit its expansion when rebuilding. Descendant expansions can stay in the
//! input: they take effect only when their parent listing is visible again.

use crate::listing::{CompactEntry, Snapshot};
use mdshared_app::dirlist::Kind;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::Range;
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

/// The visible rows of one directory in their existing sort order.
pub trait ListingSource {
    fn row_count(&self) -> usize;
    fn entry(&self, row: usize) -> Option<CompactEntry<'_>>;

    /// Find a visible row by its full native path, with case-sensitive names.
    fn row_of(&self, path: &Path) -> Option<usize>;
}

impl ListingSource for Snapshot {
    fn row_count(&self) -> usize {
        self.len()
    }

    fn entry(&self, row: usize) -> Option<CompactEntry<'_>> {
        Snapshot::entry(self, row)
    }

    fn row_of(&self, path: &Path) -> Option<usize> {
        Snapshot::row_of(self, path)
    }
}

/// What to show beneath an expanded folder. An empty listing shows no child row.
#[derive(Clone, Copy)]
pub enum Branch<'a> {
    Loading,
    Failed(&'a str),
    Listed(&'a dyn ListingSource),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status<'a> {
    Loading,
    Failed(&'a str),
}

#[derive(Clone, Copy, Debug)]
pub enum Row<'a> {
    Entry {
        /// The directory listing that owns this entry.
        directory: &'a Path,
        local_row: usize,
        entry: CompactEntry<'a>,
        depth: usize,
        expanded: bool,
    },
    /// A visual row with no entry identity and no selection target.
    Status {
        directory: &'a Path,
        depth: usize,
        status: Status<'a>,
    },
}

impl<'a> Row<'a> {
    /// Whether this row represents a selectable filesystem entry.
    pub fn is_selectable(&self) -> bool {
        matches!(self, Self::Entry { .. })
    }

    /// Nesting level beneath the projection root (`0` for direct children of root).
    pub fn depth(&self) -> usize {
        match self {
            Self::Entry { depth, .. } | Self::Status { depth, .. } => *depth,
        }
    }

    /// The owning directory path (parent folder for entries; expanded folder for status rows).
    pub fn directory(&self) -> &'a Path {
        match self {
            Self::Entry { directory, .. } | Self::Status { directory, .. } => directory,
        }
    }
}

struct Offset {
    local: Range<usize>,
    projected: usize,
}

struct Listing<'a> {
    directory: &'a Path,
    source: &'a dyn ListingSource,
    depth: usize,
    parent_row: Option<usize>,
    // Ordered by `local.start`; disjoint ranges covering `0..row_count`.
    offsets: Vec<Offset>,
}

enum Content<'a> {
    Entries {
        listing: usize,
        local: Range<usize>,
        expanded_at_end: bool,
    },
    Status {
        directory: &'a Path,
        parent_row: usize,
        depth: usize,
        status: Status<'a>,
    },
}

struct Span<'a> {
    start: usize,
    content: Content<'a>,
}

enum Work<'a> {
    Root {
        source: &'a dyn ListingSource,
    },
    Child {
        directory: &'a Path,
        branch: Branch<'a>,
        depth: usize,
    },
    Span(Content<'a>),
}

/// A view of just the visible hierarchy. An unexpanded listing takes one span
/// regardless of its row count; construction only looks up expansion candidates.
pub struct Projection<'a> {
    root: &'a Path,
    listings: Vec<Listing<'a>>,
    by_directory: HashMap<&'a Path, usize>,
    spans: Vec<Span<'a>>,
    len: usize,
    entry_count: usize,
    expanded_count: usize,
}

impl fmt::Debug for Projection<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Projection")
            .field("root", &self.root)
            .field("len", &self.len)
            .field("entry_count", &self.entry_count)
            .field("expanded_count", &self.expanded_count)
            .field("span_count", &self.spans.len())
            .finish()
    }
}

impl<'a> Projection<'a> {
    /// Paths use native [`Path`] component equality throughout. Supply each
    /// expansion by the full path of its folder row. Invisible or non-folder
    /// candidates are ignored; the first expansion for a row wins.
    pub fn new(
        root: &'a Path,
        source: &'a dyn ListingSource,
        expanded: impl IntoIterator<Item = (&'a Path, Branch<'a>)>,
    ) -> Self {
        let mut by_parent: HashMap<_, Vec<_>> = HashMap::new();
        for (directory, branch) in expanded {
            if let Some(parent) = directory.parent() {
                by_parent
                    .entry(parent)
                    .or_default()
                    .push((directory, branch));
            }
        }

        let mut projection = Self {
            root,
            listings: Vec::new(),
            by_directory: HashMap::new(),
            spans: Vec::new(),
            len: 0,
            entry_count: 0,
            expanded_count: 0,
        };
        let mut work = vec![Work::Root { source }];
        while let Some(item) = work.pop() {
            match item {
                Work::Root { source } => {
                    let candidates = by_parent.remove(root).unwrap_or_default();
                    projection.add_listing(root, source, 0, None, candidates, &mut work);
                }
                Work::Child {
                    directory,
                    branch,
                    depth,
                } => {
                    // Every expanded child is popped immediately after the non-empty
                    // parent span that ends at its owning folder row.
                    debug_assert!(projection.len > 0);
                    let parent_row = projection.len - 1;
                    match branch {
                        Branch::Listed(source) => {
                            let candidates = by_parent.remove(directory).unwrap_or_default();
                            projection.add_listing(
                                directory,
                                source,
                                depth,
                                Some(parent_row),
                                candidates,
                                &mut work,
                            );
                        }
                        Branch::Loading => projection.push_span(Content::Status {
                            directory,
                            parent_row,
                            depth,
                            status: Status::Loading,
                        }),
                        Branch::Failed(message) => projection.push_span(Content::Status {
                            directory,
                            parent_row,
                            depth,
                            status: Status::Failed(message),
                        }),
                    }
                }
                Work::Span(content) => projection.push_span(content),
            }
        }
        projection
    }

    /// Root directory of this projection.
    pub fn root(&self) -> &'a Path {
        self.root
    }

    /// Total projected rows, including nonselectable branch status rows.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Total selectable entry rows across root and all visible expanded folders.
    pub fn entry_count(&self) -> usize {
        self.entry_count
    }

    /// Number of folder rows currently expanded in this projection.
    pub fn expanded_count(&self) -> usize {
        self.expanded_count
    }

    /// Number of internal source and status spans backing this projection.
    pub fn span_count(&self) -> usize {
        self.spans.len()
    }

    /// The projected row at this visual position, including branch status rows.
    pub fn row(&self, index: usize) -> Option<Row<'a>> {
        let span = self.span_at(index)?;
        match &span.content {
            Content::Entries {
                listing,
                local,
                expanded_at_end,
            } => {
                let listing = &self.listings[*listing];
                let local_row = local.start + (index - span.start);
                Some(Row::Entry {
                    directory: listing.directory,
                    local_row,
                    entry: listing.source.entry(local_row)?,
                    depth: listing.depth,
                    expanded: *expanded_at_end && local_row == local.end - 1,
                })
            }
            Content::Status {
                directory,
                depth,
                status,
                ..
            } => Some(Row::Status {
                directory,
                depth: *depth,
                status: *status,
            }),
        }
    }

    /// The native identity of a real row. Status rows have no entry path.
    pub fn path_at(&self, index: usize) -> Option<PathBuf> {
        let Row::Entry {
            directory, entry, ..
        } = self.row(index)?
        else {
            return None;
        };
        Some(directory.join(entry.name))
    }

    pub fn row_of(&self, path: &Path) -> Option<usize> {
        let listing = &self.listings[*self.by_directory.get(path.parent()?)?];
        let (local, _) = find_entry(listing.source, path)?;
        let span = listing
            .offsets
            .partition_point(|offset| offset.local.start <= local);
        let offset = listing.offsets.get(span.checked_sub(1)?)?;
        offset
            .local
            .contains(&local)
            .then(|| offset.projected + (local - offset.local.start))
    }

    /// The parent entry, or `None` for a direct child of the root.
    pub fn parent_row(&self, index: usize) -> Option<usize> {
        let span = self.span_at(index)?;
        match &span.content {
            Content::Entries { listing, .. } => self.listings[*listing].parent_row,
            Content::Status { parent_row, .. } => Some(*parent_row),
        }
    }

    /// Remap selected entries only. Hidden, removed and status rows drop out.
    /// Compare projections from the same root and drive incarnation.
    pub fn remap_row(&self, previous: &Self, old_row: usize) -> Option<usize> {
        if self.root != previous.root {
            return None;
        }
        self.row_of(&previous.path_at(old_row)?)
    }

    /// Remap a cursor or scroll anchor. If collapse hid an entry, use its
    /// nearest visible collapsed ancestor. A status anchor uses its owner.
    /// A row that disappeared inside a still-open folder does not map to it.
    pub fn remap_anchor(&self, previous: &Self, old_row: usize) -> Option<usize> {
        if self.root != previous.root {
            return None;
        }
        let parent = match previous.row(old_row)? {
            Row::Entry {
                directory, entry, ..
            } => {
                if let Some(exact) = self.row_of(&directory.join(entry.name)) {
                    return Some(exact);
                }
                Some(directory)
            }
            Row::Status { directory, .. } => {
                if let Some(owner) = self.row_of(directory) {
                    return matches!(
                        self.row(owner)?,
                        Row::Entry { entry, .. } if entry.kind == Kind::Folder
                    )
                    .then_some(owner);
                }
                directory.parent()
            }
        };
        for directory in parent?.ancestors().take_while(|&path| path != self.root) {
            if let Some(row) = self.row_of(directory) {
                return matches!(
                    self.row(row)?,
                    Row::Entry { entry, expanded: false, .. } if entry.kind == Kind::Folder
                )
                .then_some(row);
            }
        }
        None
    }

    fn span_at(&self, index: usize) -> Option<&Span<'a>> {
        if index >= self.len {
            return None;
        }
        let pos = self.spans.partition_point(|span| span.start <= index);
        Some(&self.spans[pos - 1])
    }

    fn add_listing(
        &mut self,
        directory: &'a Path,
        source: &'a dyn ListingSource,
        depth: usize,
        parent_row: Option<usize>,
        candidates: Vec<(&'a Path, Branch<'a>)>,
        work: &mut Vec<Work<'a>>,
    ) {
        let listing = self.listings.len();
        self.by_directory.insert(directory, listing);
        self.listings.push(Listing {
            directory,
            source,
            depth,
            parent_row,
            offsets: Vec::new(),
        });

        let mut end = source.row_count();
        let mut seen_dirs =
            (candidates.len() > 1).then(|| HashSet::with_capacity(candidates.len()));
        let mut children: Vec<_> = candidates
            .into_iter()
            .filter_map(|(child, branch)| {
                if self.by_directory.contains_key(child) {
                    return None;
                }
                if let Some(seen) = seen_dirs.as_mut()
                    && !seen.insert(child)
                {
                    return None;
                }
                let (row, entry) = find_entry(source, child)?;
                (row < end && entry.kind == Kind::Folder).then_some((row, child, branch))
            })
            .collect();
        children.sort_by_key(|&(row, _, _)| row);
        children.dedup_by_key(|(row, _, _)| *row);
        self.expanded_count += children.len();

        // Stack the spans backwards so each child is visited before the next
        // sibling, without recursion or scanning any untouched sibling rows.
        let mut expanded_at_end = false;
        for (row, child, branch) in children.into_iter().rev() {
            work.push(Work::Span(Content::Entries {
                listing,
                local: row + 1..end,
                expanded_at_end,
            }));
            work.push(Work::Child {
                directory: child,
                branch,
                depth: depth + 1,
            });
            end = row + 1;
            expanded_at_end = true;
        }
        work.push(Work::Span(Content::Entries {
            listing,
            local: 0..end,
            expanded_at_end,
        }));
    }

    fn push_span(&mut self, content: Content<'a>) {
        let len = match &content {
            Content::Entries { listing, local, .. } => {
                if local.is_empty() {
                    return;
                }
                self.listings[*listing].offsets.push(Offset {
                    local: local.clone(),
                    projected: self.len,
                });
                self.entry_count = self
                    .entry_count
                    .checked_add(local.len())
                    .expect("projected entry count overflow");
                local.len()
            }
            Content::Status { .. } => 1,
        };
        self.spans.push(Span {
            start: self.len,
            content,
        });
        self.len = self
            .len
            .checked_add(len)
            .expect("projected row count overflow");
    }
}

fn find_entry<'a>(source: &'a dyn ListingSource, path: &Path) -> Option<(usize, CompactEntry<'a>)> {
    let row = source.row_of(path)?;
    let entry = source.entry(row)?;
    (entry.name == path.file_name()?).then_some((row, entry))
}
