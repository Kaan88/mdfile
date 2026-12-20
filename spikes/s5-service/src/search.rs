use crate::{
    memory::LiveMemory,
    mft::{Files, Link},
};
use memchr::memmem::Finder;
use std::{collections::BTreeSet, io, mem::size_of, thread};

const CHUNK_BYTES: usize = 4 * 1024 * 1024;

type Hit = (u64, usize);

#[derive(Default)]
pub(crate) struct Search {
    chunks: Vec<Chunk>,
}

#[derive(Default)]
struct Chunk {
    text: Vec<u8>,
    rows: Vec<Row>,
}

struct Row {
    file: u64,
    start: u32,
    link: u32,
}

#[derive(Default)]
pub(crate) struct Matches {
    pub total: usize,
    pub rows: Vec<Hit>,
}

impl Matches {
    fn hit(&mut self, hit: Hit, limit: usize) {
        self.total += 1;
        if self.rows.len() < limit {
            self.rows.push(hit);
        }
    }
}

impl Search {
    pub fn build(files: &Files, memory: LiveMemory) -> io::Result<Self> {
        memory.require("packed search view", 0)?;
        let mut chunks = Vec::new();
        let mut chunk = Chunk::default();
        for (&file, links) in files {
            for (link, name) in links.iter().enumerate() {
                let ascii = name.name.iter().all(|&unit| unit < 128);
                let name_bound = name.name.len() * if ascii { 1 } else { 12 } + 1;
                if chunk.text.len() + name_bound > CHUNK_BYTES && !chunk.rows.is_empty() {
                    chunks.push(std::mem::take(&mut chunk));
                }
                if chunk.rows.len() == chunk.rows.capacity() {
                    memory.require(
                        "packed search rows",
                        chunk.rows.capacity().max(4) * 2 * size_of::<Row>(),
                    )?;
                }
                let text_bound = chunk.text.len() + name_bound;
                if text_bound > chunk.text.capacity() {
                    let capacity = text_bound.max((2 * chunk.text.capacity()).min(CHUNK_BYTES));
                    memory.require("packed search names", capacity)?;
                    chunk.text.reserve_exact(capacity - chunk.text.len());
                }
                chunk.rows.push(Row {
                    file,
                    start: chunk.text.len() as u32,
                    link: link as u32,
                });
                if ascii {
                    chunk.text.extend(
                        name.name
                            .iter()
                            .map(|&unit| (unit as u8).to_ascii_lowercase()),
                    );
                } else {
                    chunk.text.extend_from_slice(
                        String::from_utf16_lossy(&name.name)
                            .to_lowercase()
                            .as_bytes(),
                    );
                }
                chunk.text.push(0);
            }
        }
        if !chunk.rows.is_empty() {
            chunks.push(chunk);
        }
        memory.require("packed search view", 0)?;
        Ok(Self { chunks })
    }

    pub fn find(
        &self,
        files: &Files,
        changed: &BTreeSet<u64>,
        needle: &str,
        limit: usize,
    ) -> Matches {
        if needle.is_empty() || needle.as_bytes().contains(&0) {
            return Matches::default();
        }
        let finder = Finder::new(needle);
        let threads = thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8);
        let mut hits = if self.chunks.len() <= 1 {
            scan(&self.chunks, changed, &finder, limit)
        } else {
            thread::scope(|scope| {
                let group = self.chunks.len().div_ceil(threads);
                let finder = &finder;
                let jobs: Vec<_> = self
                    .chunks
                    .chunks(group)
                    .map(|chunks| scope.spawn(move || scan(chunks, changed, finder, limit)))
                    .collect();
                let mut hits = Matches::default();
                for job in jobs {
                    let matches = job.join().unwrap();
                    hits.total += matches.total;
                    hits.rows
                        .extend(matches.rows.into_iter().take(limit - hits.rows.len()));
                }
                hits
            })
        };
        let mut edits = Matches::default();
        for &id in changed {
            if let Some(links) = files.get(&id) {
                scan_links(id, links, needle, limit, &mut edits);
            }
        }
        // Both streams are ordered by the old scan's (full file reference, link ordinal).
        // Keep the first limit from each before merging. A changed low reference can
        // displace a packed match even when the packed search alone filled the reply.
        if !edits.rows.is_empty() {
            let mut packed = hits.rows.into_iter().peekable();
            let mut edits_rows = edits.rows.into_iter().peekable();
            hits.rows = std::iter::from_fn(|| match (packed.peek(), edits_rows.peek()) {
                (Some(left), Some(right)) if left <= right => packed.next(),
                (_, Some(_)) => edits_rows.next(),
                (_, None) => packed.next(),
            })
            .take(limit)
            .collect();
        }
        hits.total += edits.total;
        hits
    }
}

pub(crate) fn scan_files(files: &Files, needle: &str, limit: usize) -> Matches {
    let mut hits = Matches::default();
    for (&id, links) in files {
        scan_links(id, links, needle, limit, &mut hits);
    }
    hits
}

fn scan_links(id: u64, links: &[Link], needle: &str, limit: usize, hits: &mut Matches) {
    for (i, link) in links.iter().enumerate() {
        if String::from_utf16_lossy(&link.name)
            .to_lowercase()
            .contains(needle)
        {
            hits.hit((id, i), limit);
        }
    }
}

fn scan(chunks: &[Chunk], changed: &BTreeSet<u64>, finder: &Finder<'_>, limit: usize) -> Matches {
    let mut hits = Matches::default();
    for chunk in chunks {
        let mut start = 0;
        let mut first_row = 0;
        while let Some(offset) = finder.find(&chunk.text[start..]) {
            let at = start + offset;
            let next =
                first_row + chunk.rows[first_row..].partition_point(|row| row.start as usize <= at);
            let row = &chunk.rows[next - 1];
            if !changed.contains(&row.file) {
                hits.hit((row.file, row.link as usize), limit);
            }
            // A name can contain the needle several times. Skip to the next name.
            first_row = next;
            start = chunk
                .rows
                .get(next)
                .map_or(chunk.text.len(), |row| row.start as usize);
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mft::Link;

    fn names(names: &[&str]) -> Vec<Link> {
        names
            .iter()
            .map(|name| Link {
                parent: 42,
                namespace: 1,
                name: name.encode_utf16().collect(),
            })
            .collect()
    }

    #[test]
    fn packed_search_keeps_each_link_once_and_merges_changes() {
        let mut files = Files::from([
            (1, names(&["BananaNA", "ÄNNA"])),
            (2, names(&["AN", "a"])),
            (3, names(&["An old link"])),
        ]);
        let search = Search::build(&files, LiveMemory::default()).unwrap();
        let mut changed = BTreeSet::new();
        assert_eq!(search.find(&files, &changed, "anana", 10).rows, [(1, 0)]);
        assert_eq!(search.find(&files, &changed, "ä", 10).rows, [(1, 1)]);
        assert_eq!(search.find(&files, &changed, "na", 1).total, 2);
        files.remove(&1);
        files.insert(3, names(&["renamed", "banana"]));
        changed.extend([1, 3]);
        assert_eq!(search.find(&files, &changed, "ana", 10).rows, [(3, 1)]);
        assert_eq!(search.find(&files, &changed, "an\0a", 10).total, 0);
    }

    #[test]
    fn capped_search_matches_the_order_of_a_fresh_scan_after_edits() {
        let mut files = Files::from([
            (3, names(&["was-missing"])),
            (10, names(&["match-1", "match-2"])),
            (20, names(&["match-3"])),
            (30, names(&["match-4"])),
        ]);
        let search = Search::build(&files, LiveMemory::default()).unwrap();
        files.insert(3, names(&["match-low", "unrelated", "match-low-link"]));
        files.insert(15, names(&["match-between"]));
        files.remove(&20);
        let changed = BTreeSet::from([3, 15, 20]);
        for limit in [0, 1, 3, 5, 20] {
            let actual = search.find(&files, &changed, "match", limit);
            let expected = scan_files(&files, "match", limit);
            assert_eq!(actual.total, 6);
            assert_eq!(actual.rows, expected.rows);
        }
    }
}
