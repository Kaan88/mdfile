//! Decisions that need no Windows call, so every platform can test them.

use std::{io, time::Duration};

/// `PHCM_EXPOSE_PLACEHOLDERS` (ntifs.h).
pub(super) const EXPOSE: i8 = 2;

/// Run `job` while this thread sees cloud placeholders as they are. Windows
/// can otherwise present one as an ordinary local file. The job does not run
/// unless the mode reads back, and its result counts only if it still does.
pub(super) fn exposed<R>(
    set: impl Fn(i8) -> i8,
    query: impl Fn() -> i8,
    job: impl FnOnce() -> io::Result<R>,
) -> io::Result<R> {
    struct Restore<F: Fn(i8) -> i8>(F, i8);
    impl<F: Fn(i8) -> i8> Drop for Restore<F> {
        fn drop(&mut self) {
            // Left exposed, this thread only refuses more.
            (self.0)(self.1);
        }
    }
    let verify = || {
        if query() == EXPOSE {
            Ok(())
        } else {
            Err(io::Error::other("cloud placeholders cannot be exposed"))
        }
    };
    let before = set(EXPOSE);
    if before < 0 {
        return Err(io::Error::other("no placeholder compatibility mode"));
    }
    let _restore = Restore(&set, before);
    verify()?;
    let result = job()?;
    verify()?;
    Ok(result)
}

/// Windows stamps files from a clock that advances in ticks of up to 15.6 ms.
const TICK: Duration = Duration::from_millis(32);

/// Was the last change of any kind to this file, a rename included, clearly
/// before the scan started? Both in 100 ns units since 1601. If not, the scan
/// may have listed another file under this name.
pub(super) fn settled(change: i64, scanned: i64) -> bool {
    change > 0
        && change
            .checked_add((TICK.as_nanos() / 100) as i64)
            .is_some_and(|end| end <= scanned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        panic::{AssertUnwindSafe, catch_unwind},
    };

    /// What a thread sees of a dehydrated file: ordinary while disguised.
    fn looks_local(mode: i8) -> bool {
        mode != EXPOSE
    }

    #[test]
    fn a_masked_placeholder_is_seen_and_the_old_mode_returns() {
        for before in [0, 1] {
            let mode = Cell::new(before);
            assert!(looks_local(mode.get()));
            let seen = exposed(
                |m| mode.replace(m),
                || mode.get(),
                || {
                    if looks_local(mode.get()) {
                        Ok("contents")
                    } else {
                        Err(io::ErrorKind::PermissionDenied.into())
                    }
                },
            );
            assert_eq!(seen.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(mode.get(), before);
            let unwound = catch_unwind(AssertUnwindSafe(|| {
                exposed(
                    |m| mode.replace(m),
                    || mode.get(),
                    || -> io::Result<()> { panic!("fixture") },
                )
            }));
            assert!(unwound.is_err());
            assert_eq!(mode.get(), before);
        }
    }

    #[test]
    fn nothing_is_touched_unless_the_mode_reads_back() {
        let ran = Cell::new(false);
        let job = || {
            ran.set(true);
            Ok(())
        };
        // Rejected outright.
        for error in [-1, -2] {
            assert!(exposed(|_| error, || EXPOSE, job).is_err());
        }
        // Accepted but not in effect, or unreadable.
        for seen in [0, 1, -2, 3] {
            assert!(exposed(|_| 0, || seen, job).is_err());
        }
        assert!(!ran.get());
        // Lost while the file was being read.
        let mode = Cell::new(0);
        let lost = exposed(
            |m| mode.replace(m),
            || mode.get(),
            || {
                mode.set(1);
                Ok("contents")
            },
        );
        assert!(lost.is_err());
    }

    #[test]
    fn only_a_change_clearly_before_the_scan_is_settled() {
        let scan = 1_000_000_000;
        assert!(settled(scan - 320_000, scan));
        for change in [scan - 319_999, scan, scan + 1, i64::MAX, 0, -1] {
            assert!(!settled(change, scan), "{change}");
        }
    }
}
