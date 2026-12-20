//! The deadline rules for one request to the helper, as a small state machine with the clock
//! passed in (so it is tested without sleeping).
//!
//! PLAN §7: if the helper does not answer a build in 2 s, mdfile shows "Windows entries are not
//! available · Retry" and the helper is killed (a hung extension does not come back). But an
//! already-invoked third-party command only warns while it is running. Native popup tracking
//! is the user's time and has no deadline.

use std::time::{Duration, Instant};

/// What to do about a slow answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// Say it is slow after this long (once).
    pub warn_after: Option<Duration>,
    /// Kill the helper after this long.
    pub kill_after: Option<Duration>,
}

impl Policy {
    pub const NONE: Policy = Policy { warn_after: None, kill_after: None };

    /// Build and expand: the user is looking at a shimmer row.
    pub fn menu(deadline: Duration) -> Policy {
        Policy {
            warn_after: None,
            kill_after: Some(deadline),
        }
    }

    /// Invoke: a third-party command may take its time and is never killed.
    pub fn invoke(warn: Duration) -> Policy {
        Policy {
            warn_after: Some(warn),
            kill_after: None,
        }
    }

    /// Release and quit: housekeeping; a helper that cannot do it is killed.
    pub fn housekeeping() -> Policy {
        Policy {
            warn_after: None,
            kill_after: Some(Duration::from_secs(1)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Keep waiting, at most this long before asking again (None: no deadline at all).
    Wait(Option<Duration>),
    /// Report "slow" now (returned once), then keep waiting.
    Warn,
    /// Kill the helper now.
    Kill,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Waiting,
    Answered,
    Killed,
}

#[derive(Debug, Clone)]
pub struct Watch {
    policy: Policy,
    sent: Instant,
    warned: bool,
    pub phase: Phase,
}

impl Watch {
    pub fn new(policy: Policy, sent: Instant) -> Watch {
        Watch {
            policy,
            sent,
            warned: false,
            phase: Phase::Waiting,
        }
    }

    /// What to do at `now`.
    pub fn poll(&mut self, now: Instant) -> Verdict {
        if self.phase != Phase::Waiting {
            return Verdict::Wait(None);
        }
        let waited = now.saturating_duration_since(self.sent);
        if let Some(k) = self.policy.kill_after {
            if waited >= k {
                self.phase = Phase::Killed;
                return Verdict::Kill;
            }
        }
        if let Some(w) = self.policy.warn_after {
            if !self.warned && waited >= w {
                self.warned = true;
                return Verdict::Warn;
            }
        }
        // sleep until the next thing that can happen
        let next = [self.policy.kill_after, self.policy.warn_after.filter(|_| !self.warned)]
            .into_iter()
            .flatten()
            .map(|d| d - waited)
            .min();
        Verdict::Wait(next)
    }

    /// The answer came. Returns how long it took, or None when it is too late (already killed).
    pub fn answered(&mut self, now: Instant) -> Option<Duration> {
        let waited = now.saturating_duration_since(self.sent);
        if self.phase != Phase::Waiting || self.policy.kill_after.is_some_and(|deadline| waited >= deadline) {
            return None;
        }
        self.phase = Phase::Answered;
        Some(waited)
    }

    pub fn warned(&self) -> bool {
        self.warned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn a_build_is_killed_at_its_deadline_and_not_before() {
        let t0 = Instant::now();
        let mut w = Watch::new(Policy::menu(MS(2000)), t0);
        assert_eq!(w.poll(t0), Verdict::Wait(Some(MS(2000))));
        assert_eq!(w.poll(t0 + MS(1500)), Verdict::Wait(Some(MS(500))));
        assert_eq!(w.answered(t0 + MS(2000)), None, "a late reply cannot cancel the watchdog");
        assert_eq!(w.poll(t0 + MS(2000)), Verdict::Kill);
        assert_eq!(w.phase, Phase::Killed);
        // a late answer is not an answer
        assert_eq!(w.answered(t0 + MS(2100)), None);
        assert_eq!(w.poll(t0 + MS(9000)), Verdict::Wait(None));
    }

    #[test]
    fn an_answer_in_time_stops_the_clock() {
        let t0 = Instant::now();
        let mut w = Watch::new(Policy::menu(MS(2000)), t0);
        assert_eq!(w.answered(t0 + MS(180)), Some(MS(180)));
        assert_eq!(w.phase, Phase::Answered);
        assert_eq!(w.poll(t0 + MS(5000)), Verdict::Wait(None), "never killed after answering");
        assert_eq!(w.answered(t0 + MS(200)), None, "one answer only");
    }

    #[test]
    fn an_invoke_warns_once_and_is_never_killed() {
        let t0 = Instant::now();
        let mut w = Watch::new(Policy::invoke(MS(2000)), t0);
        assert_eq!(w.poll(t0 + MS(100)), Verdict::Wait(Some(MS(1900))));
        assert_eq!(w.poll(t0 + MS(2500)), Verdict::Warn);
        assert!(w.warned());
        assert_eq!(w.poll(t0 + MS(2600)), Verdict::Wait(None));
        assert_eq!(w.poll(t0 + MS(600_000)), Verdict::Wait(None));
        assert_eq!(w.answered(t0 + MS(700_000)), Some(MS(700_000)));
    }

    #[test]
    fn a_popup_waits_for_ever() {
        let t0 = Instant::now();
        let mut w = Watch::new(Policy::NONE, t0);
        assert_eq!(w.poll(t0 + MS(3_600_000)), Verdict::Wait(None));
    }

    #[test]
    fn warn_and_kill_together_warn_first() {
        let t0 = Instant::now();
        let mut w = Watch::new(
            Policy {
                warn_after: Some(MS(500)),
                kill_after: Some(MS(2000)),
            },
            t0,
        );
        assert_eq!(w.poll(t0), Verdict::Wait(Some(MS(500))));
        assert_eq!(w.poll(t0 + MS(600)), Verdict::Warn);
        assert_eq!(w.poll(t0 + MS(700)), Verdict::Wait(Some(MS(1300))));
        assert_eq!(w.poll(t0 + MS(2000)), Verdict::Kill);
    }

    #[test]
    fn a_clock_before_the_send_counts_as_zero() {
        let t0 = Instant::now() + MS(1000);
        let mut w = Watch::new(Policy::menu(MS(2000)), t0);
        assert_eq!(w.poll(t0 - MS(500)), Verdict::Wait(Some(MS(2000))));
    }
}
