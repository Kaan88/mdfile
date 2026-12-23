//! The parent's side: start the helper when it is first needed, ask, and end it when it
//! does not answer.

use super::protocol::{Answer, Item, Message};
use super::{ARGUMENT, IDLE};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, WaitForSingleObject};

/// How long a helper may take to say that it is up.
const START_WITHIN: Duration = Duration::from_secs(20);
/// How long one batch may take. Most take well under a second; a bin that has to make
/// room, a sleeping disk and a scanner can take many.
const ANSWER_WITHIN: Duration = Duration::from_secs(60);
/// How long an ended process may take to be gone. A thread that waits for a device in the
/// kernel goes only when the device answers.
const GONE_WITHIN: Duration = Duration::from_secs(5);

/// Why there is no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostFault {
    /// The helper never got the request.
    NotSent(String),
    /// It may have acted on it. `ended`: it is certain to do nothing more.
    Unknown { reason: String, ended: bool },
}

/// The helper of one owner, started when it is first asked. Dropping this ends it.
pub struct ShellHost {
    program: PathBuf,
    answer_within: Duration,
    running: Option<Running>,
    next_id: u32,
}

struct Running {
    child: Child,
    /// Ends the helper when it is closed, which happens however this process ends.
    _job: OwnedHandle,
    requests: Sender<Vec<u8>>,
    answers: Receiver<io::Result<Message>>,
    last_used: Instant,
}

impl ShellHost {
    /// The helper is this very program: the file that Windows started this process from.
    pub fn this_program() -> io::Result<ShellHost> {
        ShellHost::at(std::env::current_exe()?)
    }

    /// The helper is the program at `program`. For the tests, whose own program is not
    /// mdfile. Never a path that came from outside.
    #[doc(hidden)]
    pub fn at(program: PathBuf) -> io::Result<ShellHost> {
        // Anything else would be looked for along the search path.
        if !program.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the helper needs a full path",
            ));
        }
        Ok(ShellHost {
            program,
            answer_within: ANSWER_WITHIN,
            running: None,
            next_id: 1,
        })
    }

    /// Change how long one batch may take.
    #[doc(hidden)]
    pub fn answer_within(mut self, time: Duration) -> ShellHost {
        self.answer_within = time;
        self
    }

    /// The helper's process, if there is one now.
    #[doc(hidden)]
    pub fn process(&self) -> Option<u32> {
        self.running.as_ref().map(|running| running.child.id())
    }

    /// Have the items recycled. The answers are in the items' order, one for each.
    pub(crate) fn recycle(&mut self, items: Vec<Item>) -> Result<Vec<Answer>, HostFault> {
        let not_sent = |error: io::Error| HostFault::NotSent(error.to_string());
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let count = items.len();
        let request = Message::Recycle { id, items }
            .to_bytes()
            .map_err(not_sent)?;
        // Well before the helper's own time is up, or the request could cross its end.
        if self
            .running
            .as_ref()
            .is_some_and(|running| running.last_used.elapsed() > IDLE / 2)
        {
            self.end();
        }
        let running = match self.running.take() {
            Some(running) => running,
            None => Running::start(&self.program).map_err(not_sent)?,
        };
        let running = self.running.insert(running);
        if running.requests.send(request).is_err() {
            // The thread that talks to it is gone, and the request with it.
            self.end();
            return Err(HostFault::NotSent("the helper had ended".to_string()));
        }
        let reason = match running.answers.recv_timeout(self.answer_within) {
            Ok(Ok(Message::Recycled { id: to, answers })) if to == id && answers.len() == count => {
                running.last_used = Instant::now();
                return Ok(answers);
            }
            Ok(Ok(_)) => "Windows' helper answered something else".to_string(),
            Ok(Err(error)) => format!("Windows' helper broke off: {error}"),
            Err(RecvTimeoutError::Timeout) => "Windows did not answer in time".to_string(),
            Err(RecvTimeoutError::Disconnected) => "Windows' helper ended".to_string(),
        };
        let ended = self.end();
        Err(HostFault::Unknown { reason, ended })
    }

    /// End the helper, whatever it is doing. True when it is certain to be gone.
    fn end(&mut self) -> bool {
        self.running.take().is_none_or(Running::end)
    }
}

impl Drop for ShellHost {
    fn drop(&mut self) {
        self.end();
    }
}

impl Running {
    fn start(program: &Path) -> io::Result<Running> {
        let job = job()?;
        let mut child = Command::new(program)
            .arg(ARGUMENT)
            .current_dir(system_folder()?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let (Some(mut input), Some(mut output)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            return Err(io::Error::other("the helper has no pipes"));
        };
        // Until the job has it, only the closed pipe would end it. It does nothing before
        // it is asked, so that is soon enough.
        // SAFETY: both handles are live and this process's own.
        let assigned =
            unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) };
        if assigned == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            return Err(error);
        }
        // Reading and writing pipes cannot be given up on, so they have a thread, which
        // ends when the helper does.
        let (requests, to_send) = mpsc::channel::<Vec<u8>>();
        let (answer, answers) = mpsc::channel();
        let talk = move || {
            use std::io::Write;
            let read = |output: &mut _| match Message::read(output) {
                Ok(Some(message)) => Ok(message),
                Ok(None) => Err(io::ErrorKind::UnexpectedEof.into()),
                Err(error) => Err(error),
            };
            let mut next = read(&mut output);
            loop {
                let last = next.is_err();
                if answer.send(next).is_err() || last {
                    return;
                }
                let Ok(request) = to_send.recv() else {
                    return;
                };
                next = input
                    .write_all(&request)
                    .and_then(|()| input.flush())
                    .and_then(|()| read(&mut output));
            }
        };
        let running = Running {
            child,
            _job: job,
            requests,
            answers,
            last_used: Instant::now(),
        };
        let started = std::thread::Builder::new()
            .name("mdfile-shell-host".into())
            .spawn(talk)
            .and_then(|_| match running.answers.recv_timeout(START_WITHIN) {
                Ok(Ok(Message::Ready { process })) if process == running.child.id() => Ok(()),
                Ok(Ok(_)) => Err(io::Error::other("the helper said something else")),
                Ok(Err(error)) => Err(error),
                Err(_) => Err(io::ErrorKind::TimedOut.into()),
            });
        match started {
            Ok(()) => Ok(running),
            Err(error) => {
                running.end();
                Err(io::Error::new(
                    error.kind(),
                    format!("Windows' helper did not start: {error}"),
                ))
            }
        }
    }

    fn end(mut self) -> bool {
        // It fails for a process that has ended already, which the wait then shows.
        let _ = self.child.kill();
        let wait = GONE_WITHIN.as_millis() as u32;
        // SAFETY: a live process handle of our own.
        unsafe { WaitForSingleObject(self.child.as_raw_handle(), wait) == WAIT_OBJECT_0 }
    }
}

/// A job that ends its processes when its last handle is closed, by this process or by
/// Windows after it. What the helper starts itself is not in it: a program somebody opened
/// from the shell's menu lives on.
fn job() -> io::Result<OwnedHandle> {
    // SAFETY: no name and no attributes; the new handle is ours, and the limits are a
    // plain struct of the size that is passed.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(job);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
            | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        let set = SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::addr_of!(limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }
}

/// `C:\Windows\System32`, wherever it is.
fn system_folder() -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut buffer = [0u16; 512];
    // SAFETY: the buffer is passed with its own length.
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(std::ffi::OsString::from_wide(&buffer[..length]).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_is_never_looked_up() {
        assert!(ShellHost::at("mdfile.exe".into()).is_err());
        assert!(ShellHost::at(r"\mdfile.exe".into()).is_err());
        assert!(ShellHost::this_program().is_ok());
    }

    /// A program that is not the helper, `cmd` with an argument it does not know, says
    /// nothing useful: nothing is sent, and nothing keeps running.
    #[test]
    fn another_program_gets_no_request() {
        let program = system_folder().expect("a system folder").join("where.exe");
        let mut host = ShellHost::at(program).expect("a full path");
        let item = Item {
            path: vec![1],
            volume: 1,
            file: 1,
        };
        assert!(matches!(
            host.recycle(vec![item]),
            Err(HostFault::NotSent(_))
        ));
        assert_eq!(host.process(), None);
    }
}
