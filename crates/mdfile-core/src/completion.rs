//! Address-bar filesystem work. Parsing and admission are lexical. Only the closure passed to
//! `OpSlot::start` touches the filesystem. A replacement or drop cancels without joining; the
//! slot's permit stays with the worker until even an abandoned OS call actually returns.

use crate::address::{EnvLookup, parse_address};
use crate::location::{FolderPath, Location};
use crate::net::{CancelSignal, NetServices, OpKind, OpSlot, SlotPoll, StartOpError};
use std::io;
use std::time::Instant;

/// One navigation intent for the active pane. A file address never activates the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Destination {
    pub folder: FolderPath,
    pub select: Option<FileTarget>,
}

/// Exact directory entry, including the spelling returned by the filesystem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileTarget {
    pub name: String,
    pub hidden: bool,
}

type ResolveFile = fn(&FolderPath) -> io::Result<FileTarget>;

#[derive(Debug, PartialEq, Eq)]
pub enum Query {
    Children { folder: FolderPath, prefix: String },
    Submit(FolderPath),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    Children {
        folder: FolderPath,
        names: Vec<String>,
    },
    Navigate(Destination),
}

impl Query {
    /// Parse the whole draft so URL escapes, relative segments and `%variables%` follow the
    /// same rules as Enter. A separator after the leaf asks for its children instead.
    pub fn complete(text: &str, base: &Location, env: &impl EnvLookup) -> Option<Self> {
        let raw = text.trim().trim_matches('"');
        let folder = parse_address(raw, Some(base), env)
            .ok()?
            .as_folder()?
            .clone();
        let (folder, prefix) = if folder.is_root()
            || raw.ends_with(['/', '\\'])
            || matches!(raw.rsplit(['/', '\\']).next(), Some("." | ".."))
            || (raw.starts_with('%') && raw.ends_with('%') && raw.matches('%').count() == 2)
        {
            (folder, String::new())
        } else {
            (folder.parent()?, folder.leaf_name()?.to_owned())
        };
        Some(Self::Children { folder, prefix })
    }

    pub fn siblings(segment: FolderPath) -> Self {
        Self::Children {
            folder: segment.parent().unwrap_or(segment),
            prefix: String::new(),
        }
    }

    fn run(self, cancel: &CancelSignal, resolve_file: ResolveFile) -> io::Result<Reply> {
        match self {
            Self::Submit(path) => {
                let meta = std::fs::metadata(path.to_path_buf())?;
                let dest = if meta.is_dir() {
                    Destination {
                        folder: path,
                        select: None,
                    }
                } else if meta.is_file() {
                    if cancel.is_cancelled() {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    Destination {
                        folder: path.parent().ok_or(io::ErrorKind::InvalidInput)?,
                        select: Some(resolve_file(&path)?),
                    }
                } else {
                    return Err(io::ErrorKind::InvalidInput.into());
                };
                Ok(Reply::Navigate(dest))
            }
            Self::Children { folder, prefix } => {
                let prefix = prefix.to_lowercase();
                let mut names = Vec::new();
                let mut entries = std::fs::read_dir(folder.to_path_buf())?;
                // Bound both the work for a rare prefix and the size of a popup. No full
                // listing, per-entry stat, recursive traversal or unbounded sort.
                for _ in 0..32_768 {
                    if cancel.is_cancelled() {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    let Some(entry) = entries.next() else { break };
                    let entry = entry?;
                    let Ok(name) = entry.file_name().into_string() else {
                        continue;
                    };
                    if name.to_lowercase().starts_with(&prefix) && entry.file_type()?.is_dir() {
                        names.push(name);
                        if names.len() == 128 {
                            break;
                        }
                    }
                }
                names.sort_by_cached_key(|s| s.to_lowercase());
                Ok(Reply::Children { folder, names })
            }
        }
    }
}

#[derive(Default)]
pub struct Lookup(OpSlot<io::Result<Reply>>);

impl Lookup {
    pub fn start(
        &mut self,
        net: &NetServices,
        query: Query,
        now: Instant,
        resolve_file: ResolveFile,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<(), StartOpError> {
        let (path, kind) = match &query {
            Query::Children { folder, .. } => (folder, OpKind::Completion),
            Query::Submit(path) => (path, OpKind::Stat),
        };
        self.0.start(
            &net.address_probes(),
            path.clone().into(),
            kind,
            (kind == OpKind::Stat).then_some(crate::listing::TIMEOUT_AFTER),
            now,
            wake,
            move |cancel| query.run(cancel, resolve_file),
        )?;
        Ok(())
    }

    pub fn cancel(&mut self) {
        self.0.cancel();
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.0.next_deadline()
    }

    pub fn poll(&mut self, now: Instant) -> Option<io::Result<Reply>> {
        match self.0.poll_io(now) {
            SlotPoll::Ready(_, value) => Some(value),
            SlotPoll::TimedOut { .. } => Some(Err(io::ErrorKind::TimedOut.into())),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::NoEnv;
    use crate::net::{DEFAULT_COMPLETION_DEADLINE, ServerKey};

    fn location(s: &str) -> Location {
        parse_address(s, None, &NoEnv).unwrap()
    }

    fn resolve(path: &FolderPath) -> io::Result<FileTarget> {
        Ok(FileTarget {
            name: path.leaf_name().unwrap().to_owned(),
            hidden: false,
        })
    }

    #[test]
    fn saturated_unc_lane_leaves_capacity_for_drive_probes() {
        let net = NetServices::default();
        let now = Instant::now();
        let held: Vec<_> = (0..net.config().max_total_remote_ops)
            .map(|i| {
                let loc = location(&format!(r"\\server{i}\share"));
                let (permit, handle) = net.acquire(&loc, OpKind::FolderRead, now).unwrap();
                handle.mark_abandoned();
                permit
            })
            .collect();
        assert_eq!(held.len(), net.limiter().total_remote_ops());
        let c = location(r"C:\work");
        let probe = net.address_probes().acquire(&c, OpKind::Stat, now).unwrap();
        assert_eq!(net.limiter().total_remote_ops(), held.len());
        assert_eq!(net.limiter().local_ops(), 0);
        drop(probe);
    }

    #[test]
    fn slow_completion_does_not_quarantine_unclassified_drive() {
        let net = NetServices::default();
        let now = Instant::now();
        let mut lookup = Lookup::default();
        let c = location(r"C:\work");
        let (_, worker) = lookup
            .0
            .prepare(
                &net.address_probes(),
                c.clone(),
                OpKind::Completion,
                None,
                now,
                None,
            )
            .unwrap();
        let end = now + DEFAULT_COMPLETION_DEADLINE;
        assert_eq!(
            lookup.poll(end).unwrap().unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert!(worker.is_cancelled());
        assert!(net.address_probes().acquire(&c, OpKind::Stat, end).is_ok());
        assert!(
            net.reachability()
                .check_server(&ServerKey::drive('C'), end)
                .is_none()
        );
        worker.finish(Err(io::ErrorKind::Interrupted.into()));
    }

    #[test]
    fn unresolved_drive_probes_cannot_starve_local_work_and_follow_volume_feed() {
        use crate::net::MappedDriveTable;
        use std::sync::Arc;
        let net = NetServices::default();
        let probes = net.address_probes();
        let now = Instant::now();
        let z = location(r"Z:\offline");
        let held: Vec<_> = (0..net.config().max_ops_per_server)
            .map(|_| probes.acquire(&z, OpKind::Stat, now).unwrap())
            .collect();
        assert!(matches!(
            probes.acquire(&z, OpKind::Completion, now),
            Err(StartOpError::Busy(_))
        ));
        assert_eq!(net.limiter().local_ops(), 0);
        assert_eq!(net.limiter().total_remote_ops(), 0);
        assert!(matches!(
            net.address_probes().acquire(&z, OpKind::Stat, now),
            Err(StartOpError::Busy(_))
        ));
        let local = location(r"C:\work");
        assert!(net.acquire(&local, OpKind::FolderRead, now).is_ok());
        assert!(probes.acquire(&local, OpKind::Stat, now).is_ok());
        drop(held);
        assert!(probes.acquire(&z, OpKind::Stat, now).is_ok());
        let table = Arc::new(MappedDriveTable::default());
        let net = NetServices::with_classifier(table.clone());
        let probes = net.address_probes();
        table.set_mapped_unc('Z', "nas");
        net.reachability()
            .record_timeout_server(&ServerKey::unc("nas"), now);
        assert!(matches!(
            probes.acquire(&z, OpKind::Stat, now),
            Err(StartOpError::Unreachable(_))
        ));
        assert!(probes.reachability().server_key(&local).is_none());
    }

    #[test]
    fn prefix_and_parent_follow_address_parser() {
        let base = location(r"D:\Projects\old");
        let env = |key: &str| (key == "ROOT").then(|| r"D:\Projects".to_string());
        for (draft, prefix) in [
            (r"..\md", "md"),
            ("\"D:/Projects/md", "md"),
            ("file:///D:/Projects/m%64", "md"),
            (r"%ROOT%\md", "md"),
            (r"%ROOT%\", ""),
            ("..", ""),
        ] {
            assert_eq!(
                Query::complete(draft, &base, &env),
                Some(Query::Children {
                    folder: base.as_folder().unwrap().parent().unwrap(),
                    prefix: prefix.into()
                })
            );
        }
        assert_eq!(Query::complete(r"\\server\", &base, &env), None);
    }

    #[test]
    fn abandoned_and_timed_out_workers_still_count_and_cannot_publish() {
        let mut lookup = Lookup::default();
        let net = NetServices::default();
        let now = Instant::now();
        let unc = location(r"\\nas\share");
        let server = ServerKey::unc("nas");
        let mut admit = || {
            lookup
                .0
                .prepare(&net, unc.clone(), OpKind::Completion, None, now, None)
                .unwrap()
                .1
        };
        let old = admit();
        let latest = admit();
        assert_eq!(net.limiter().abandoned_ops(&server), 1);
        assert!(old.is_cancelled());
        old.finish(Err(io::ErrorKind::NotFound.into()));
        assert!(lookup.poll(now).is_none());
        let end = now + DEFAULT_COMPLETION_DEADLINE;
        assert_eq!(
            lookup.poll(end).unwrap().unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert!(latest.is_cancelled());
        assert_eq!(net.limiter().abandoned_ops(&server), 1);
        assert!(matches!(
            lookup.start(
                &net,
                Query::siblings(unc.as_folder().unwrap().clone()),
                end,
                resolve,
                || {}
            ),
            Err(StartOpError::Unreachable(_))
        ));
        latest.finish(Err(io::ErrorKind::Interrupted.into()));
        assert_eq!(net.limiter().in_flight_ops(&server), 0);
    }

    #[test]
    fn real_worker_filters_directories_and_selects_instead_of_executing() {
        let root = location(env!("CARGO_MANIFEST_DIR"))
            .as_folder()
            .unwrap()
            .clone();
        let mut lookup = Lookup::default();
        let net = NetServices::default();
        let mut run = |q| {
            let (tx, rx) = std::sync::mpsc::channel();
            let now = Instant::now();
            let budget = if matches!(q, Query::Submit(_)) {
                crate::listing::TIMEOUT_AFTER
            } else {
                DEFAULT_COMPLETION_DEADLINE
            };
            lookup
                .start(&net, q, now, resolve, move || {
                    let _ = tx.send(());
                })
                .unwrap();
            assert_eq!(lookup.deadline(), Some(now + budget));
            rx.recv_timeout(DEFAULT_COMPLETION_DEADLINE).unwrap();
            lookup.poll(Instant::now()).unwrap().unwrap()
        };
        assert_eq!(
            run(Query::Children {
                folder: root.clone(),
                prefix: "SR".into()
            }),
            Reply::Children {
                folder: root.clone(),
                names: vec!["src".into()]
            }
        );
        assert_eq!(
            run(Query::Children {
                folder: root.clone(),
                prefix: "Cargo".into()
            }),
            Reply::Children {
                folder: root.clone(),
                names: vec![]
            }
        );
        assert_eq!(
            run(Query::Submit(root.join_segment("Cargo.toml"))),
            Reply::Navigate(Destination {
                folder: root,
                select: Some(FileTarget {
                    name: "Cargo.toml".into(),
                    hidden: false
                })
            })
        );
    }
}
