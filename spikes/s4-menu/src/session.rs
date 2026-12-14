//! The driver's side of the helper: start it, send requests, wait for answers under a deadline,
//! kill it when it stalls, start it again. Plain std (processes, pipes, a reader thread), so it
//! runs and is tested on Linux against `fakehelper`.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use crate::protocol::{decode, encode, Line, Mem, Request, Response};
use crate::watch::{Policy, Verdict, Watch};

const EXIT_POLL: Duration = Duration::from_millis(5);
const REAP_AFTER_KILL: Duration = Duration::from_millis(100);

/// What the reader thread passes on.
#[derive(Debug)]
pub enum Incoming {
    Msg(Response, Instant),
    /// A line that is not ours (an extension printing), or ours but not understood.
    Noise(String),
    /// Stdout closed. The child may still be running.
    Eof(Instant),
    /// The writer could not deliver a request.
    WriteFailed(String),
}

/// How a request ended.
#[derive(Debug)]
pub enum Outcome {
    /// The answer, and the round trip as the driver saw it.
    Answer { resp: Response, rtt: Duration, warned: bool },
    /// No answer by the deadline: the helper was killed (`kill_ms`: how long the kill took).
    Killed { after: Duration, kill_ms: f64 },
    /// The helper went away before answering (crash).
    Died { after: Duration, exit: Option<String> },
    /// The request could not even be written (helper already gone).
    SendFailed(String),
}

pub struct Helper {
    exe: PathBuf,
    args: Vec<String>,
    child: Option<Child>,
    writer: Option<Sender<String>>,
    rx: Receiver<Incoming>,
    pub pid: u32,
    /// Spawn → `Ready` line.
    pub start_ms: f64,
    pub ready_mem: Mem,
    next_id: u64,
    /// Lines that were not protocol lines, kept for the report.
    pub noise: Vec<String>,
    /// Answers that arrived for an earlier request (after a warn, or out of order).
    pub stale: u32,
    pub alive: bool,
}

impl Helper {
    /// Start the helper and wait for its `Ready` line (at most `ready_within`).
    pub fn start(exe: &Path, args: &[String], ready_within: Duration) -> Result<Helper, String> {
        let t0 = Instant::now();
        let mut child = Command::new(exe)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
        let stdout = child.stdout.take().expect("piped");
        let mut stdin = child.stdin.take().expect("piped");
        let (tx, rx) = channel();
        let (writer, requests) = channel::<String>();
        let write_events = tx.clone();
        std::thread::spawn(move || {
            for line in requests {
                if let Err(e) = writeln!(stdin, "{line}").and_then(|_| stdin.flush()) {
                    let _ = write_events.send(Incoming::WriteFailed(format!("cannot write to the helper: {e}")));
                    return;
                }
            }
        });
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match r.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => {
                        let _ = tx.send(Incoming::Eof(Instant::now()));
                        return;
                    }
                    Ok(_) => {
                        // an extension may print anything, not only UTF-8
                        let line = String::from_utf8_lossy(&buf);
                        let msg = match decode::<Response>(&line) {
                            Line::Msg(m) => Incoming::Msg(m, Instant::now()),
                            Line::Noise(s) | Line::Bad(s) => Incoming::Noise(s),
                        };
                        if tx.send(msg).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        let pid = child.id();
        let mut h = Helper {
            exe: exe.to_path_buf(),
            args: args.to_vec(),
            child: Some(child),
            writer: Some(writer),
            rx,
            pid,
            start_ms: 0.0,
            ready_mem: Mem::default(),
            next_id: 1,
            noise: Vec::new(),
            stale: 0,
            alive: true,
        };
        let deadline = t0 + ready_within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                h.kill();
                return Err(format!("the helper was not ready within {} ms; killed", ready_within.as_millis()));
            }
            match h.rx.recv_timeout(left) {
                Ok(Incoming::Msg(Response::Ready { mem, .. }, at)) => {
                    h.start_ms = ms(at - t0);
                    h.ready_mem = mem;
                    return Ok(h);
                }
                Ok(Incoming::Msg(other, _)) => h.noise.push(format!("before ready: {other:?}")),
                Ok(Incoming::Noise(s)) => h.noise.push(s),
                Ok(Incoming::Eof(_)) | Err(RecvTimeoutError::Disconnected) => {
                    let exit = h.wait_for_exit(deadline);
                    if exit.is_none() {
                        h.kill();
                        return Err("the helper closed stdout before it was ready and did not exit; killed".into());
                    }
                    return Err(format!("the helper exited before it was ready ({})", exit.unwrap()));
                }
                Ok(Incoming::WriteFailed(e)) => return Err(e),
                Err(RecvTimeoutError::Timeout) => {
                    h.kill();
                    return Err(format!("the helper was not ready within {} ms; killed", ready_within.as_millis()));
                }
            }
        }
    }

    /// The same helper program started again (after a kill or a crash).
    pub fn restart(&mut self, ready_within: Duration) -> Result<(), String> {
        self.kill();
        let fresh = Helper::start(&self.exe, &self.args, ready_within)?;
        let noise = std::mem::take(&mut self.noise);
        *self = fresh;
        self.noise.splice(0..0, noise);
        Ok(())
    }

    pub fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Queue a write. The worker owns the pipe and can block without holding up any deadline.
    pub fn send(&mut self, req: &Request) -> Result<(), String> {
        let Some(writer) = &self.writer else { return Err("the helper's input is closed".into()) };
        writer.send(encode(req)).map_err(|_| "the helper's writer has exited".into())
    }

    /// What has come in, without waiting.
    pub fn try_recv(&mut self) -> Option<Incoming> {
        self.rx.try_recv().ok()
    }

    /// Send `req` and wait for its answer under `policy`. A stalled helper is killed;
    /// `on_warn` is called once when an invoke is slow.
    pub fn call(&mut self, req: &Request, policy: Policy, mut on_warn: impl FnMut(Duration)) -> Outcome {
        let sent = Instant::now();
        if let Err(e) = self.send(req) {
            return Outcome::SendFailed(e);
        }
        let mut watch = Watch::new(policy, sent);
        loop {
            let wait = match watch.poll(Instant::now()) {
                Verdict::Kill => {
                    let k0 = Instant::now();
                    self.kill();
                    return Outcome::Killed {
                        after: k0 - sent,
                        kill_ms: ms(k0.elapsed()),
                    };
                }
                Verdict::Warn => {
                    on_warn(sent.elapsed());
                    continue;
                }
                Verdict::Wait(w) => w,
            };
            let got = match wait {
                Some(d) => self.rx.recv_timeout(d),
                None => self.rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match got {
                Err(RecvTimeoutError::Timeout) => continue,
                Ok(Incoming::Noise(s)) => self.noise.push(s),
                Ok(Incoming::Msg(resp, at)) => {
                    if resp.id() != Some(req.id()) {
                        self.stale += 1;
                        continue;
                    }
                    let warned = watch.warned();
                    if let Some(rtt) = watch.answered(at) {
                        return Outcome::Answer { resp, rtt, warned };
                    }
                }
                Ok(Incoming::Eof(at)) => return self.disconnected(sent, at, policy),
                Err(RecvTimeoutError::Disconnected) => return self.disconnected(sent, Instant::now(), policy),
                Ok(Incoming::WriteFailed(_)) => return self.disconnected(sent, Instant::now(), policy),
            }
        }
    }

    fn disconnected(&mut self, sent: Instant, at: Instant, policy: Policy) -> Outcome {
        self.writer = None;
        let deadline = policy.kill_after.map_or_else(|| at + Duration::from_secs(1), |limit| sent + limit);
        let Some(exit) = self.wait_for_exit(deadline) else {
            let k0 = Instant::now();
            self.kill();
            return Outcome::Killed {
                after: k0 - sent,
                kill_ms: ms(k0.elapsed()),
            };
        };
        Outcome::Died {
            after: at.saturating_duration_since(sent),
            exit: Some(exit.to_string()),
        }
    }

    fn wait_for_exit(&mut self, deadline: Instant) -> Option<ExitStatus> {
        loop {
            if let Some(status) = self.child.as_mut()?.try_wait().ok()? {
                self.alive = false;
                self.writer = None;
                return Some(status);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            std::thread::sleep(left.min(EXIT_POLL));
        }
    }

    /// Kill the process (TerminateProcess on Windows) and reap it.
    pub fn kill(&mut self) {
        self.writer = None;
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
        }
        if self.wait_for_exit(Instant::now() + REAP_AFTER_KILL).is_none() {
            if let Some(mut child) = self.child.take() {
                // Never put an unconditional wait on the caller, even after a kill.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
        }
        self.alive = false;
    }

    /// Ask it to quit; kill it when it does not within a second.
    pub fn quit(mut self) {
        let id = self.next_id();
        let policy = Policy::housekeeping();
        let deadline = Instant::now() + policy.kill_after.expect("housekeeping deadline");
        if self.alive {
            if let Outcome::Answer { resp: Response::Bye { .. }, .. } = self.call(&Request::Quit { id }, policy, |_| {}) {
                self.writer = None;
                if self.wait_for_exit(deadline).is_some() {
                    return;
                }
            }
        }
        self.kill();
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if self.alive {
            self.kill();
        }
    }
}

pub fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}
