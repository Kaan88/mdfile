//! Files and text on the Windows clipboard, for one window.
//!
//! Every call that can wait for another program runs on one worker, started by the first
//! copy: nothing here happens before the first frame or on the window's thread. The host
//! sends a request, then drains [`Clipboard::poll`] on its wake.
//!
//! After our files are on the clipboard the worker watches it, and says when it no longer
//! holds them. A cut read from another program is kept open until its move has finished,
//! because only then may that program be told.

pub mod hdrop;
#[cfg(windows)]
mod system;

use mdfile_core::clipboard::{Effect, Marks, Offer, Pasted};
use std::{
    collections::BTreeMap,
    io,
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

pub type Files = Box<dyn FnOnce() -> Vec<PathBuf> + Send>;
pub type Text = Box<dyn FnOnce() -> String + Send>;

enum Job {
    Files(Effect, Files),
    Text(Text),
    Read,
    Finish(u64, Pasted),
}

#[derive(Debug)]
pub enum Event {
    /// Our files are on the clipboard. `marks` says which, for shading a cut.
    Wrote {
        effect: Effect,
        marks: Arc<Marks>,
    },
    WroteText,
    /// The clipboard no longer holds the files last reported by `Wrote`.
    Lost,
    /// Nothing was put there. `effect` is that of the files, or `None` for text.
    Failed {
        effect: Option<Effect>,
        error: io::Error,
    },
    /// The answer to one `read`. `None` if there are no files on the clipboard.
    Read(io::Result<Option<Offer>>),
}

pub enum Content<'a> {
    Files {
        paths: &'a [PathBuf],
        effect: Effect,
    },
    Text(&'a str),
}

pub struct Taken<H> {
    pub paths: Vec<PathBuf>,
    pub effect: Effect,
    /// A cut to report on once its move is done.
    pub cut: Option<H>,
}

/// The real clipboard, or a stand-in for it. Lives on the worker.
pub trait Backend {
    type Cut;
    /// Replace the clipboard's content. On failure it is either as it was or empty.
    fn put(&mut self, content: Content<'_>) -> io::Result<()>;
    /// Whether the clipboard still has what `put` last put there. `None` if another program
    /// kept it too busy to look.
    fn ours(&mut self) -> Option<bool>;
    fn take(&mut self) -> io::Result<Option<Taken<Self::Cut>>>;
    /// The whole cut was moved: tell its source, and take it off the clipboard.
    fn moved(&mut self, cut: Self::Cut);
    /// Sleep until the bell rings, the clipboard may have changed, or `limit` is over.
    fn wait(&mut self, bell: &Bell, limit: Option<Duration>);
}

/// Wakes the worker. On Windows an event, so that it can wait for messages at the same time.
pub struct Bell {
    #[cfg(windows)]
    event: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(not(windows))]
    rung: (std::sync::Mutex<bool>, std::sync::Condvar),
}

#[cfg(not(windows))]
impl Bell {
    fn new() -> io::Result<Self> {
        Ok(Self {
            rung: Default::default(),
        })
    }

    pub fn ring(&self) {
        *self.rung.0.lock().unwrap() = true;
        self.rung.1.notify_one();
    }

    pub fn wait(&self, limit: Option<Duration>) {
        let rung = self.rung.0.lock().unwrap();
        let mut rung = match limit {
            Some(limit) => {
                let woken = self.rung.1.wait_timeout_while(rung, limit, |rung| !*rung);
                woken.unwrap().0
            }
            None => self.rung.1.wait_while(rung, |rung| !*rung).unwrap(),
        };
        *rung = false;
    }
}

struct Worker {
    jobs: mpsc::Sender<Job>,
    events: mpsc::Receiver<Event>,
    bell: Arc<Bell>,
}

impl Worker {
    fn hang_up(&mut self) {
        // Close the channel before ringing, or the worker could look, find it open and sleep.
        self.jobs = mpsc::channel().0;
        self.bell.ring();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.hang_up();
    }
}

type Wake = Arc<dyn Fn() + Send + Sync>;
type Run = dyn Fn(mpsc::Receiver<Job>, mpsc::Sender<Event>, Arc<Bell>, Wake) + Send + Sync;

/// Disabled by default, so that no test or measurement touches the real clipboard.
#[derive(Default)]
pub struct Clipboard {
    run: Option<Arc<Run>>,
    worker: Option<Worker>,
}

impl Clipboard {
    #[cfg(windows)]
    pub fn system() -> Self {
        Self::with_backend(system::System::new)
    }

    #[cfg(not(windows))]
    pub fn system() -> Self {
        Self::default()
    }

    /// `make` runs on the worker, at the first request. The backend never leaves that thread.
    pub fn with_backend<B: Backend + 'static>(
        make: impl Fn() -> io::Result<B> + Send + Sync + 'static,
    ) -> Self {
        Self {
            run: Some(Arc::new(move |jobs, events, bell, wake| {
                run(&make, &jobs, &events, &bell, &*wake);
            })),
            worker: None,
        }
    }

    /// Put files on the clipboard. `list` runs on the worker, so it may walk a large selection.
    pub fn put_files(
        &mut self,
        effect: Effect,
        list: impl FnOnce() -> Vec<PathBuf> + Send + 'static,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> io::Result<()> {
        self.send(Job::Files(effect, Box::new(list)), wake)
    }

    pub fn put_text(
        &mut self,
        text: impl FnOnce() -> String + Send + 'static,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> io::Result<()> {
        self.send(Job::Text(Box::new(text)), wake)
    }

    /// Ask what a paste would bring. The answer is one [`Event::Read`].
    pub fn read(&mut self, wake: impl Fn() + Send + Sync + 'static) -> io::Result<()> {
        self.send(Job::Read, wake)
    }

    /// How the move of an offered cut ended. Call it once every step has truly finished;
    /// say `Part` if anything at all stayed behind.
    pub fn finish(&mut self, ticket: u64, outcome: Pasted) {
        if let Some(worker) = &self.worker
            && worker.jobs.send(Job::Finish(ticket, outcome)).is_ok()
        {
            worker.bell.ring();
        }
    }

    /// `wake` is kept by the worker from the first request on.
    fn send(&mut self, job: Job, wake: impl Fn() + Send + Sync + 'static) -> io::Result<()> {
        let run = self.run.clone().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "The clipboard is not available in this build",
            )
        })?;
        let worker = match &self.worker {
            Some(worker) => worker,
            None => {
                let (jobs, job_queue) = mpsc::channel();
                let (event_queue, events) = mpsc::channel();
                let bell = Arc::new(Bell::new()?);
                let rung = bell.clone();
                thread::Builder::new()
                    .name("mdfile-clipboard".into())
                    .spawn(move || run(job_queue, event_queue, rung, Arc::new(wake)))?;
                self.worker.insert(Worker { jobs, events, bell })
            }
        };
        if worker.jobs.send(job).is_err() {
            self.worker = None;
            return Err(io::Error::other("The clipboard worker stopped"));
        }
        worker.bell.ring();
        Ok(())
    }

    /// The window closes. The process may end right after this, and with it a copy that is
    /// still on its way, so wait for the worker, but no longer than `limit`. Nothing is
    /// asked of the clipboard after this. False if the worker was not done in time.
    pub fn close(&mut self, limit: Duration) -> bool {
        self.run = None;
        let Some(mut worker) = self.worker.take() else {
            return true;
        };
        worker.hang_up();
        let end = Instant::now() + limit;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match worker.events.recv_timeout(left) {
                Ok(_) => {}
                // It is gone, and did everything it was asked before that.
                Err(mpsc::RecvTimeoutError::Disconnected) => return true,
                Err(mpsc::RecvTimeoutError::Timeout) => return false,
            }
        }
    }

    /// Drain on every wake. A worker that died says so once and is started again on the
    /// next request; whatever it was watching is no longer ours to vouch for.
    pub fn poll(&mut self) -> Option<Event> {
        match self.worker.as_ref()?.events.try_recv() {
            Ok(event) => Some(event),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.worker = None;
                Some(Event::Lost)
            }
        }
    }
}

/// Cuts read but not yet reported on. More than this many unfinished moves of cuts at once
/// is not real use; the oldest is then never reported, which loses nothing.
const OPEN_CUTS: usize = 16;

/// When to look again at a clipboard that was too busy to say whose content it has. The
/// change that made it busy has been announced already, and may never be again.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

fn run<B: Backend>(
    make: &dyn Fn() -> io::Result<B>,
    jobs: &mpsc::Receiver<Job>,
    events: &mpsc::Sender<Event>,
    bell: &Bell,
    wake: &dyn Fn(),
) {
    let mut backend: Option<B> = None;
    let mut cuts = BTreeMap::new();
    let mut tickets = 0;
    // Whether the host believes our files are on the clipboard.
    let mut held = false;
    let tell = |event| {
        if events.send(event).is_ok() {
            wake();
        }
    };
    loop {
        match jobs.try_recv() {
            Err(mpsc::TryRecvError::Disconnected) => return,
            Err(mpsc::TryRecvError::Empty) => match &mut backend {
                Some(backend) => {
                    let mut limit = None;
                    if held {
                        match backend.ours() {
                            Some(true) => {}
                            Some(false) => {
                                held = false;
                                tell(Event::Lost);
                            }
                            None => limit = Some(LOOK_AGAIN),
                        }
                    }
                    backend.wait(bell, limit);
                }
                None => bell.wait(None),
            },
            Ok(job) => {
                let effect = match &job {
                    Job::Files(effect, _) => Some(*effect),
                    _ => None,
                };
                let failed = |error| Event::Failed { effect, error };
                let ready = match &mut backend {
                    Some(backend) => Ok(backend),
                    None => make().map(|made| backend.insert(made)),
                };
                let backend = match (ready, &job) {
                    (Ok(backend), _) => backend,
                    (Err(error), Job::Read) => {
                        tell(Event::Read(Err(error)));
                        continue;
                    }
                    (Err(error), _) => {
                        tell(failed(error));
                        continue;
                    }
                };
                match job {
                    Job::Files(effect, list) => {
                        let paths = list();
                        let put = backend.put(Content::Files {
                            paths: &paths,
                            effect,
                        });
                        match put {
                            Ok(()) => {
                                held = true;
                                let marks = Arc::new(match effect {
                                    Effect::Move => Marks::new(&paths),
                                    Effect::Copy => Marks::default(),
                                });
                                tell(Event::Wrote { effect, marks });
                            }
                            Err(error) => tell(failed(error)),
                        }
                    }
                    Job::Text(text) => match backend.put(Content::Text(&text())) {
                        Ok(()) => {
                            if std::mem::take(&mut held) {
                                tell(Event::Lost);
                            }
                            tell(Event::WroteText);
                        }
                        Err(error) => tell(failed(error)),
                    },
                    Job::Read => tell(Event::Read(backend.take().map(|taken| {
                        taken.map(|taken| {
                            tickets += 1;
                            if let Some(cut) = taken.cut {
                                cuts.insert(tickets, cut);
                                if cuts.len() > OPEN_CUTS {
                                    cuts.pop_first();
                                }
                            }
                            Offer {
                                paths: taken.paths,
                                effect: taken.effect,
                                ticket: tickets,
                            }
                        })
                    }))),
                    Job::Finish(ticket, outcome) => {
                        if let Some(cut) = cuts.remove(&ticket)
                            && outcome == Pasted::All
                        {
                            backend.moved(cut);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
