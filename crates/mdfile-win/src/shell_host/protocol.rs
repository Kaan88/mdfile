//! What the helper and its parent say to each other, over the helper's standard input
//! and output.
//!
//! ```text
//! "MDSH"  version (u16)  kind (u16)  length of the body (u32)  body
//! ```
//!
//! Numbers are little-endian and paths are counted UTF-16, so that any name Windows
//! allows gets through. Every length is checked against its limit before anything is read
//! or reserved for it, and a message that is not exactly right ends the conversation:
//! there is no way to find the next one.

use mdfile_core::ops::bin::MAX_BATCH;
use std::io::{self, Read, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Both sides are the same program, so there is one version and no negotiation. It
/// differs only when the program was replaced under a running mdfile.
pub const VERSION: u16 = 2;

/// The longest path Windows knows, in UTF-16 units.
pub const MAX_PATH_UNITS: usize = 32_767;

/// How often somebody who waits for an answer looks up.
pub const LOOK_EVERY: Duration = Duration::from_millis(100);

/// The longest body: a full batch of the longest paths.
pub const MAX_BODY: usize = 16 + MAX_BATCH * (32 + 2 * MAX_PATH_UNITS);

const MAGIC: [u8; 4] = *b"MDSH";
const HEADER: usize = 12;

/// One item to recycle: a path, and the file that has to be there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub path: Vec<u16>,
    pub volume: u64,
    pub file: u128,
}

/// What became of one item, as Windows told the helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    /// Windows reported success and named the new item in the bin.
    Recycled = 1,
    /// Windows reported a failure.
    Failed = 2,
    /// Windows was about to delete it for good, and was stopped.
    WouldBePermanent = 3,
    /// Another file had the name by then.
    Exchanged = 4,
    /// Windows was about to touch something other than the item.
    Strayed = 5,
    /// Its turn never came: Windows was not let at it.
    NotReached = 6,
    /// Windows' answers do not say what became of it.
    Unclear = 7,
    /// Right before its turn it did not fit in the bin any more.
    NoRoom = 8,
    /// Right before its turn it could not be measured, or was of a kind that does not go.
    Unchecked = 9,
    /// Another program had it open so that it could still grow.
    InUse = 10,
    /// The shell reads its path as another one.
    Misread = 11,
    /// The shell could not be told about it, so Windows was never asked.
    NotAsked = 12,
    /// Windows was let at it, the batch ended, and no word came about it.
    Interrupted = 13,
}

impl State {
    fn from_byte(byte: u8) -> Option<State> {
        [
            State::Recycled,
            State::Failed,
            State::WouldBePermanent,
            State::Exchanged,
            State::Strayed,
            State::NotReached,
            State::Unclear,
            State::NoRoom,
            State::Unchecked,
            State::InUse,
            State::Misread,
            State::NotAsked,
            State::Interrupted,
        ]
        .into_iter()
        .find(|state| *state as u8 == byte)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub state: State,
    /// The HRESULT that goes with it. For an item that was stopped it is a failure, unless
    /// Windows reported the item as done all the same.
    pub code: i32,
    /// The new item's path in the bin. Only with [`State::Recycled`].
    pub place: Vec<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// The helper's first words: it is up and speaks this version.
    Ready { process: u32 },
    /// Send these to the Recycle Bin, in this order, as one operation.
    Recycle { id: u32, items: Vec<Item> },
    /// The answer to the request with this number, one for each item.
    Recycled { id: u32, answers: Vec<Answer> },
    /// The request with this number is not done, and Windows is getting on with it.
    Working { id: u32 },
    /// Do not begin with any more items of the request with this number. It is answered as
    /// usual. The only message that may come while a request is being worked on.
    Stop { id: u32 },
}

impl Message {
    /// The whole message. An error when something in it is over its limit.
    pub fn to_bytes(&self) -> io::Result<Vec<u8>> {
        let mut body = Vec::new();
        let kind: u16 = match self {
            Message::Ready { process } => {
                body.extend(process.to_le_bytes());
                1
            }
            Message::Recycle { id, items } => {
                body.extend(id.to_le_bytes());
                put_count(&mut body, items.len(), MAX_BATCH)?;
                for item in items {
                    body.extend(item.volume.to_le_bytes());
                    body.extend(item.file.to_le_bytes());
                    put_path(&mut body, &item.path)?;
                }
                2
            }
            Message::Recycled { id, answers } => {
                body.extend(id.to_le_bytes());
                put_count(&mut body, answers.len(), MAX_BATCH)?;
                for answer in answers {
                    body.push(answer.state as u8);
                    body.extend(answer.code.to_le_bytes());
                    put_path(&mut body, &answer.place)?;
                }
                3
            }
            Message::Working { id } => {
                body.extend(id.to_le_bytes());
                4
            }
            Message::Stop { id } => {
                body.extend(id.to_le_bytes());
                5
            }
        };
        debug_assert!(body.len() <= MAX_BODY);
        let mut bytes = Vec::with_capacity(HEADER + body.len());
        bytes.extend(MAGIC);
        bytes.extend(VERSION.to_le_bytes());
        bytes.extend(kind.to_le_bytes());
        bytes.extend((body.len() as u32).to_le_bytes());
        bytes.extend(body);
        Ok(bytes)
    }

    pub fn write(&self, to: &mut impl Write) -> io::Result<()> {
        to.write_all(&self.to_bytes()?)?;
        to.flush()
    }

    /// The next message, or `None` when the other side has closed its end between two.
    pub fn read(from: &mut impl Read) -> io::Result<Option<Message>> {
        let mut header = [0u8; HEADER];
        let mut have = 0;
        while have < HEADER {
            match from.read(&mut header[have..]) {
                Ok(0) if have == 0 => return Ok(None),
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(read) => have += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        let mut header = Body(&header);
        if header.take::<4>()? != MAGIC {
            return Err(malformed("this is no message"));
        }
        if u16::from_le_bytes(header.take()?) != VERSION {
            return Err(malformed("the other side is another version of mdfile"));
        }
        let kind = u16::from_le_bytes(header.take()?);
        let length = u32::from_le_bytes(header.take()?) as usize;
        if length > MAX_BODY {
            return Err(malformed("the message is too long"));
        }
        let mut body = vec![0; length];
        from.read_exact(&mut body)?;
        let mut body = Body(&body);
        let message = match kind {
            1 => Message::Ready {
                process: u32::from_le_bytes(body.take()?),
            },
            2 => Message::Recycle {
                id: u32::from_le_bytes(body.take()?),
                items: body.list(|body| {
                    Ok(Item {
                        volume: u64::from_le_bytes(body.take()?),
                        file: u128::from_le_bytes(body.take()?),
                        path: body.path()?,
                    })
                })?,
            },
            3 => Message::Recycled {
                id: u32::from_le_bytes(body.take()?),
                answers: body.list(|body| {
                    let [state] = body.take()?;
                    Ok(Answer {
                        state: State::from_byte(state).ok_or_else(|| malformed("no such state"))?,
                        code: i32::from_le_bytes(body.take()?),
                        place: body.path()?,
                    })
                })?,
            },
            4 => Message::Working {
                id: u32::from_le_bytes(body.take()?),
            },
            5 => Message::Stop {
                id: u32::from_le_bytes(body.take()?),
            },
            _ => return Err(malformed("no such message")),
        };
        if !body.0.is_empty() {
            return Err(malformed("the message has more in it than it says"));
        }
        Ok(Some(message))
    }
}

/// The parent's wait for the answer to request `id`, which asked about `count` items. It may
/// take as long as it needs, but the helper has to say something every `quiet`. An error
/// says why there is no answer; the helper may still have acted on the request. `waiting`
/// is called every [`LOOK_EVERY`] in the meantime.
pub fn wait_for_answer(
    answers: &Receiver<io::Result<Message>>,
    id: u32,
    count: usize,
    quiet: Duration,
    waiting: &mut dyn FnMut(),
) -> Result<Vec<Answer>, String> {
    let mut heard = Instant::now();
    loop {
        waiting();
        let left = quiet.saturating_sub(heard.elapsed());
        return match answers.recv_timeout(left.min(LOOK_EVERY)) {
            Ok(Ok(Message::Working { id: of })) if of == id => {
                heard = Instant::now();
                continue;
            }
            Err(RecvTimeoutError::Timeout) if heard.elapsed() < quiet => continue,
            Ok(Ok(Message::Recycled { id: to, answers })) if to == id && answers.len() == count => {
                Ok(answers)
            }
            Ok(Ok(_)) => Err("Windows' helper answered something else".to_string()),
            Ok(Err(error)) => Err(format!("Windows' helper broke off: {error}")),
            Err(RecvTimeoutError::Timeout) => Err("Windows did not answer in time".to_string()),
            Err(RecvTimeoutError::Disconnected) => Err("Windows' helper ended".to_string()),
        };
    }
}

fn malformed(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

fn put_count(body: &mut Vec<u8>, count: usize, limit: usize) -> io::Result<()> {
    if count > limit {
        return Err(malformed("too much for one message"));
    }
    body.extend((count as u32).to_le_bytes());
    Ok(())
}

fn put_path(body: &mut Vec<u8>, path: &[u16]) -> io::Result<()> {
    put_count(body, path.len(), MAX_PATH_UNITS)?;
    body.extend(path.iter().flat_map(|unit| unit.to_le_bytes()));
    Ok(())
}

/// What is left of a body.
struct Body<'a>(&'a [u8]);

impl Body<'_> {
    fn take<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let (first, rest) = self
            .0
            .split_first_chunk::<N>()
            .ok_or_else(|| malformed("the message is cut short"))?;
        self.0 = rest;
        Ok(*first)
    }

    fn count(&mut self, limit: usize) -> io::Result<usize> {
        let count = u32::from_le_bytes(self.take()?) as usize;
        if count > limit {
            return Err(malformed("too much for one message"));
        }
        Ok(count)
    }

    fn list<T>(&mut self, mut one: impl FnMut(&mut Self) -> io::Result<T>) -> io::Result<Vec<T>> {
        let count = self.count(MAX_BATCH)?;
        (0..count).map(|_| one(self)).collect()
    }

    fn path(&mut self) -> io::Result<Vec<u16>> {
        let units = self.count(MAX_PATH_UNITS)?;
        (0..units)
            .map(|_| self.take().map(u16::from_le_bytes))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples() -> Vec<Message> {
        let odd: Vec<u16> = "C:\\a\\ş\u{1F4C4}"
            .encode_utf16()
            .chain([0xD800, 1])
            .collect();
        vec![
            Message::Ready { process: 77 },
            Message::Recycle {
                id: 5,
                items: vec![
                    Item {
                        path: odd.clone(),
                        volume: u64::MAX,
                        file: u128::MAX - 1,
                    },
                    Item {
                        path: Vec::new(),
                        volume: 0,
                        file: 0,
                    },
                ],
            },
            Message::Recycled {
                id: u32::MAX,
                answers: vec![
                    Answer {
                        state: State::Recycled,
                        code: 0x0027_0008,
                        place: odd,
                    },
                    Answer {
                        state: State::Unclear,
                        code: -1,
                        place: Vec::new(),
                    },
                ],
            },
            Message::Working { id: 8 },
            Message::Stop { id: 9 },
        ]
    }

    fn read(mut bytes: &[u8]) -> io::Result<Option<Message>> {
        Message::read(&mut bytes)
    }

    #[test]
    fn messages_arrive_as_they_were_sent() {
        let mut stream = Vec::new();
        for message in samples() {
            message.write(&mut stream).expect("within the limits");
        }
        let mut stream = stream.as_slice();
        for message in samples() {
            assert_eq!(
                Message::read(&mut stream).expect("a message"),
                Some(message)
            );
        }
        assert_eq!(Message::read(&mut stream).expect("the end"), None);
    }

    #[test]
    fn the_longest_batch_fits() {
        let item = Item {
            path: vec![b'x'.into(); MAX_PATH_UNITS],
            volume: 1,
            file: 1,
        };
        let full = Message::Recycle {
            id: 1,
            items: vec![item.clone(); MAX_BATCH],
        };
        let bytes = full.to_bytes().expect("the limit itself is allowed");
        assert!(bytes.len() <= HEADER + MAX_BODY);
        assert_eq!(read(&bytes).expect("a message"), Some(full));
        let more = Message::Recycle {
            id: 1,
            items: vec![item.clone(); MAX_BATCH + 1],
        };
        assert!(more.to_bytes().is_err());
        let longer = Item {
            path: vec![1; MAX_PATH_UNITS + 1],
            ..item
        };
        let longer = Message::Recycle {
            id: 1,
            items: vec![longer],
        };
        assert!(longer.to_bytes().is_err());
    }

    /// A batch that gets on may take longer than the time it has between two signs of life.
    #[test]
    fn progress_buys_time_and_nothing_else_does() {
        use std::sync::mpsc;
        const QUIET: Duration = Duration::from_millis(400);
        let answers = vec![Answer {
            state: State::NotReached,
            code: 0,
            place: Vec::new(),
        }];
        let done = Message::Recycled {
            id: 7,
            answers: answers.clone(),
        };
        let (send, receive) = mpsc::channel();
        let expected = answers.clone();
        let helper = std::thread::spawn(move || {
            for _ in 0..12 {
                std::thread::sleep(QUIET / 8);
                send.send(Ok(Message::Working { id: 7 })).expect("heard");
            }
            send.send(Ok(done)).expect("heard");
        });
        let mut looks = 0;
        let answer = wait_for_answer(&receive, 7, 1, QUIET, &mut || looks += 1);
        assert_eq!(answer, Ok(expected));
        assert!(looks > 12, "{looks}");
        helper.join().expect("it ends");

        let said = |messages: Vec<io::Result<Message>>| {
            let (send, receive) = mpsc::channel();
            for message in messages {
                send.send(message).expect("the other end is here");
            }
            let short = Duration::from_millis(1);
            let answer = wait_for_answer(&receive, 7, 1, short, &mut || {});
            drop(send);
            answer
        };
        // Silence, another request's progress or answer, too few answers, and an end.
        assert!(said(Vec::new()).is_err_and(|why| why.contains("in time")));
        assert!(said(vec![Ok(Message::Working { id: 7 })]).is_err_and(|why| why.contains("time")));
        for wrong in [
            Message::Working { id: 6 },
            Message::Ready { process: 7 },
            Message::Recycled {
                id: 6,
                answers: answers.clone(),
            },
            Message::Recycled {
                id: 7,
                answers: Vec::new(),
            },
        ] {
            assert!(said(vec![Ok(wrong)]).is_err_and(|why| why.contains("something else")));
        }
        let broken = Err(io::ErrorKind::UnexpectedEof.into());
        assert!(said(vec![broken]).is_err_and(|why| why.contains("broke off")));
    }

    #[test]
    fn a_message_cut_anywhere_is_an_error() {
        for message in samples() {
            let bytes = message.to_bytes().expect("within the limits");
            for length in 1..bytes.len() {
                assert!(read(&bytes[..length]).is_err(), "{message:?} at {length}");
            }
        }
    }

    #[test]
    fn what_is_not_exactly_right_is_refused() {
        let good = samples()[1].to_bytes().expect("within the limits");
        let with = |at: usize, new: &[u8]| {
            let mut bytes = good.clone();
            bytes[at..at + new.len()].copy_from_slice(new);
            read(&bytes)
        };
        assert!(with(0, b"X").is_err());
        assert!(with(4, &(VERSION + 1).to_le_bytes()).is_err());
        assert!(with(6, &9u16.to_le_bytes()).is_err());
        // Lengths that promise more than there may be are refused before anything is read.
        assert!(with(8, &(MAX_BODY as u32 + 1).to_le_bytes()).is_err());
        assert!(with(HEADER + 4, &u32::MAX.to_le_bytes()).is_err());
        assert!(with(HEADER + 32, &u32::MAX.to_le_bytes()).is_err());
        // More in the body than the lists account for.
        let mut longer = good.clone();
        longer.push(0);
        longer[8..12].copy_from_slice(&((good.len() - HEADER + 1) as u32).to_le_bytes());
        assert!(read(&longer).is_err());
        // A state nobody knows.
        let mut answer = samples()[2].to_bytes().expect("within the limits");
        answer[HEADER + 8] = 99;
        assert!(read(&answer).is_err());
    }
}
