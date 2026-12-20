use crate::win::{invalid, memory_usage};
use std::{fmt, io};

const MIB: usize = 1024 * 1024;
pub const DEFAULT_MIB: u32 = 3072;

#[derive(Clone, Copy)]
pub struct LiveMemory(usize);

impl Default for LiveMemory {
    fn default() -> Self {
        Self(DEFAULT_MIB as usize * MIB)
    }
}

impl LiveMemory {
    #[cfg(test)]
    pub(crate) fn reject_growth() -> Self {
        Self(0)
    }

    pub fn from_mib(text: &str) -> io::Result<Self> {
        let mib = text
            .parse::<u32>()
            .ok()
            .filter(|n| (64..=8192).contains(n))
            .ok_or_else(|| invalid("live-memory ceiling must be 64–8192 MiB"))?;
        Ok(Self(mib as usize * MIB))
    }

    pub fn bytes(self) -> usize {
        self.0
    }

    pub fn require(self, structure: &'static str, growth: usize) -> io::Result<()> {
        self.check(memory_usage()?.private_bytes, structure, growth)
    }

    fn check(self, private: usize, structure: &'static str, growth: usize) -> io::Result<()> {
        // Admit each bounded allocation only if it fits alongside the existing indexes,
        // reserving room for small runtime, pipe and allocator allocations.
        if private.saturating_add(growth).saturating_add(2 * MIB) > self.0 {
            return Err(io::Error::other(LimitReached {
                structure,
                private,
                growth,
                limit: self.0,
            }));
        }
        Ok(())
    }
}

#[derive(Debug)]
struct LimitReached {
    structure: &'static str,
    private: usize,
    growth: usize,
    limit: usize,
}

impl fmt::Display for LimitReached {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "live-memory ceiling refused {} (private_bytes={}, requested_bytes={}, ceiling_bytes={})",
            self.structure, self.private, self.growth, self.limit
        )
    }
}

impl std::error::Error for LimitReached {}

pub fn is_limit(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|cause| cause.is::<LimitReached>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_for_the_old_index_before_admitting_growth() {
        let ceiling = LiveMemory::from_mib("64").unwrap();
        assert!(ceiling.check(56 * MIB, "packed view", 5 * MIB).is_ok());
        let error = ceiling.check(56 * MIB, "packed view", 7 * MIB).unwrap_err();
        assert!(is_limit(&error));
        assert!(error.to_string().contains("packed view"));
        assert_eq!(LiveMemory::default().bytes(), 3072 * MIB);
        assert!(LiveMemory::from_mib("0").is_err());
    }
}
