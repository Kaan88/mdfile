//! Asking Windows once more for a folder it refused.

use super::HostFault;
use super::protocol::{Answer, State};
use std::time::Duration;

/// `COPYENGINE_E_ACCESS_DENIED_SRC`.
const ACCESS_DENIED: i32 = 0x8027_0021_u32 as i32;

/// Windows says "access denied" to a folder with a read-only file somewhere in it and leaves
/// it whole. Two seconds later it takes the same folder (each time on Windows Server 2025,
/// 2026-12-23; why is not known). Without this, no folder with a `.git` in it could be
/// deleted. The last pause is the one that was seen to do; the shorter ones are a try.
pub(crate) const PAUSES: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(300),
    Duration::from_secs(2),
];

/// An answer that did not come: why, and whether the helper is certain to do nothing more.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NoAnswer {
    pub reason: String,
    pub ended: bool,
}

/// The first item that Windows refused so that it is worth asking again. It ended its
/// batch: the items behind it were not reached.
pub(crate) fn refused(answers: &[Answer]) -> Option<usize> {
    let refused = |answer: &Answer| answer.state == State::Failed && answer.code == ACCESS_DENIED;
    answers.iter().position(refused)
}

/// Ask for one item again after each of the pauses, until Windows says something else than
/// before. What it said about the other items is not this function's to lose, so only this
/// item's `answer` changes, and only an answer to it is lost when none comes. If the
/// question never got out, the first answer stands.
pub(crate) fn ask(
    answer: &mut Answer,
    pauses: &[Duration],
    go_on: &mut dyn FnMut() -> bool,
    mut again: impl FnMut(&mut dyn FnMut() -> bool) -> Result<Vec<Answer>, HostFault>,
) -> Result<(), NoAnswer> {
    for pause in pauses {
        std::thread::sleep(*pause);
        if !go_on() {
            break;
        }
        match again(go_on) {
            Ok(answers) => match answers.into_iter().next() {
                // Stopped before its turn: the refusal is still what there is to say.
                Some(new) if new.state == State::NotReached => break,
                Some(new) => *answer = new,
                None => break,
            },
            Err(HostFault::NotSent(_)) => break,
            Err(HostFault::Unknown { reason, ended }) => return Err(NoAnswer { reason, ended }),
        }
        if refused(std::slice::from_ref(answer)).is_none() {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(state: State, code: i32) -> Answer {
        Answer {
            state,
            code,
            place: Vec::new(),
        }
    }

    /// Run it on a refused item with these replies, one after the other.
    fn asked(
        replies: Vec<Result<Vec<Answer>, HostFault>>,
    ) -> (Answer, Result<(), NoAnswer>, usize) {
        let mut item = answer(State::Failed, ACCESS_DENIED);
        let (mut replies, mut count) = (replies.into_iter(), 0);
        let said = ask(&mut item, &[Duration::ZERO; 3], &mut || true, |_| {
            count += 1;
            replies.next().expect("it asks no more often than that")
        });
        (item, said, count)
    }

    #[test]
    fn only_a_folder_that_was_denied_is_worth_it() {
        let went = answer(State::Recycled, 0);
        let denied = answer(State::Failed, ACCESS_DENIED);
        assert_eq!(refused(&[went.clone(), denied.clone()]), Some(1));
        assert_eq!(refused(&[went, answer(State::Failed, -1)]), None);
        assert_eq!(refused(&[answer(State::InUse, ACCESS_DENIED)]), None);
    }

    #[test]
    fn it_asks_until_windows_says_something_else() {
        let denied = || Ok(vec![answer(State::Failed, ACCESS_DENIED)]);
        let went = answer(State::Recycled, 0);
        let (item, said, count) = asked(vec![denied(), Ok(vec![went.clone()])]);
        assert_eq!((item, said, count), (went, Ok(()), 2));
        let (item, _, count) = asked(vec![denied(), denied(), denied()]);
        assert_eq!(
            (item.state, item.code, count),
            (State::Failed, ACCESS_DENIED, 3)
        );
        let other = answer(State::Failed, -1);
        assert_eq!(asked(vec![Ok(vec![other.clone()])]).0, other);
    }

    /// The first answer stands unless there is a better one.
    #[test]
    fn a_question_that_never_got_out_changes_nothing() {
        let first = answer(State::Failed, ACCESS_DENIED);
        for reply in [
            Err(HostFault::NotSent("no helper".to_string())),
            Ok(Vec::new()),
            Ok(vec![answer(State::NotReached, -1)]),
        ] {
            assert_eq!(asked(vec![reply]), (first.clone(), Ok(()), 1));
        }
        let mut item = first.clone();
        let said = ask(&mut item, &PAUSES, &mut || false, |_| panic!("cancelled"));
        assert_eq!((item, said), (first, Ok(())));
    }

    #[test]
    fn an_answer_that_never_came_says_whether_the_helper_is_gone() {
        for ended in [true, false] {
            let fault = HostFault::Unknown {
                reason: "too late".to_string(),
                ended,
            };
            let lost = NoAnswer {
                reason: "too late".to_string(),
                ended,
            };
            assert_eq!(asked(vec![Err(fault)]).1, Err(lost));
        }
    }
}
