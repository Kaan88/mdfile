//! Process data shared with the address bar and listing. No filesystem probes from input.
use super::{Alias, PINS, Sidebar, Skin, Target};
use mdfile_core::address::{NoEnv, parse_address};
use mdfile_core::completion::Destination;
use mdfile_core::location::{FolderPath, Location, PathRoot};
use mdfile_core::sidebar::{DriveFeed, DriveMap, DriveUpdate, SidebarStore};
use std::sync::{Arc, mpsc};

#[derive(Default)]
pub struct Places {
    pub store: SidebarStore,
    pub classifier: Arc<DriveMap>,
    feed: Option<DriveFeed>,
    #[cfg(test)]
    pub fixture_update: Option<DriveUpdate>,
    #[cfg(test)]
    pub fixture_retirement: Option<(char, Arc<std::sync::atomic::AtomicBool>)>,
    #[cfg(test)]
    pub fixture_on_ready: Option<DriveUpdate>,
    #[cfg(test)]
    pub fixture_drive: Option<(char, FolderPath)>,
    received_rows: bool,
    pins: Vec<(Alias, FolderPath)>,
    resolving: Option<mpsc::Receiver<Vec<(Alias, FolderPath)>>>,
}

impl Places {
    pub fn retirement(&self, letter: char) -> Arc<std::sync::atomic::AtomicBool> {
        #[cfg(test)]
        if let Some((drive, token)) = &self.fixture_retirement
            && *drive == letter
        {
            return token.clone();
        }
        self.feed
            .as_ref()
            .map(|feed| feed.retirement(letter))
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub fn fixture_pin(&mut self, folder: FolderPath) {
        self.pins.push((Alias::Videos, folder));
    }
    pub fn load(&mut self, skin: Skin, store: SidebarStore) -> Sidebar {
        self.store = store;
        Sidebar::new(skin, Default::default(), &[])
    }

    pub fn start(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        let wake = Arc::new(wake);
        let signal = wake.clone();
        self.store.start(move || signal());
        // Isolated startup fixtures exercise storage without probing the host.
        if std::env::var_os("MDFILE_SKIP_DISCOVERY").is_some() {
            return;
        }
        if cfg!(windows) {
            let signal = wake.clone();
            match DriveFeed::start(self.store.clone(), move || signal()) {
                Ok(feed) => self.feed = Some(feed),
                Err(e) => eprintln!("mdfile: cannot start drive updates: {e}"),
            }
        }
        // KF_FLAG_DONT_VERIFY: redirects are locations, not permission to contact a server.
        let (tx, rx) = mpsc::sync_channel(1);
        self.resolving = Some(rx);
        let _ = std::thread::Builder::new()
            .name("sidebar-pins".into())
            .spawn(move || {
                let pins = PINS
                    .iter()
                    .filter_map(|&(alias, _, _)| {
                        let raw = alias.resolve().ok()??;
                        let folder = parse_address(&raw.replace('%', "%%"), None, &NoEnv).ok()?;
                        Some((alias, folder.as_folder()?.clone()))
                    })
                    .collect();
                if tx.send(pins).is_ok() {
                    wake();
                }
            });
    }

    /// Install once, then fan out to every pane (including pending destinations).
    pub fn poll(&mut self, sidebar: &mut Sidebar) {
        if let Some((prefs, cache)) = self.store.take() {
            sidebar.restore_preferences(prefs);
            if !self.received_rows {
                sidebar.set_drives(&cache);
                for drive in &mut sidebar.drives {
                    drive.unresolved = true;
                }
            }
            if let Some(feed) = &self.feed {
                feed.seed(cache);
            }
        }
        if let Some(rx) = &self.resolving
            && let Ok(pins) = rx.try_recv()
        {
            self.pins = pins;
            self.resolving = None;
        }
    }

    pub fn poll_drives(&mut self, sidebar: &mut Sidebar) -> Option<DriveUpdate> {
        let live = || self.feed.as_ref()?.take();
        #[cfg(test)]
        let update = self.fixture_update.take().or_else(live)?;
        #[cfg(not(test))]
        let update = live()?;
        self.classifier.install(&update);
        self.received_rows = true;
        if update.topology_changed() {
            sidebar.input.clear_drives();
        }
        sidebar.replace_drives(&update.rows, |letter| update.changed(letter));
        for drive in &mut sidebar.drives {
            drive.unresolved = update.unresolved(drive.letter);
        }
        Some(update)
    }

    pub fn destination(&self, target: Target) -> Option<Destination> {
        let folder = match target {
            Target::Known(alias) => self.pins.iter().find(|(a, _)| *a == alias)?.1.clone(),
            Target::Drive(c) => {
                #[cfg(test)]
                if let Some((letter, path)) = &self.fixture_drive {
                    assert_eq!(c, *letter, "unexpected drive destination");
                    return Some(Destination {
                        folder: path.clone(),
                        select: None,
                    });
                }
                FolderPath::new(PathRoot::drive(c)?, Vec::new())
            }
        };
        Some(Destination {
            folder,
            select: None,
        })
    }

    pub fn selected(&self, location: &Location) -> Option<Target> {
        let folder = location.as_folder()?;
        if let Some((a, _)) = self.pins.iter().find(|(_, path)| path == folder) {
            return Some(Target::Known(*a));
        }
        match folder.root() {
            PathRoot::Drive(letter) if folder.is_root() => Some(Target::Drive(*letter)),
            _ => None,
        }
    }
}

#[test]
fn redirected_pin_navigates_to_the_actual_folder_and_selects_only_exact_matches() {
    let mut places = Places::default();
    let folder = FolderPath::new(PathRoot::unc("fixture", "share"), vec!["docs".into()]);
    places.pins.push((Alias::Documents, folder.clone()));
    let pin = Target::Known(Alias::Documents);
    assert_eq!(places.destination(pin).unwrap().folder, folder);
    assert_eq!(places.selected(&folder.join_segment("child").into()), None);
    assert_eq!(places.selected(&folder.into()), Some(pin));
    let drive = Target::Drive('Z');
    let root = places.destination(drive).unwrap().folder;
    assert_eq!(places.selected(&root.into()), Some(drive));
}
