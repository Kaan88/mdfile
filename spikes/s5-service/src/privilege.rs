use crate::win::{Handle, check, invalid};
use std::io;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Security::*;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const CAPACITY: usize = 64;

#[repr(C)]
struct Privileges {
    count: u32,
    entries: [LUID_AND_ATTRIBUTES; CAPACITY],
}

pub struct Token(Handle);

impl Token {
    pub fn current() -> io::Result<Self> {
        let mut handle = null_mut();
        // SAFETY: current process pseudo-handle and writable output pointer.
        check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) })?;
        Ok(Self(Handle::new(handle)?))
    }

    fn read(&self) -> io::Result<Privileges> {
        let mut state = Privileges {
            count: 0,
            entries: [LUID_AND_ATTRIBUTES::default(); CAPACITY],
        };
        let mut bytes = 0;
        // SAFETY: repr(C) storage for TOKEN_PRIVILEGES including its variable-length array.
        check(unsafe {
            GetTokenInformation(
                self.0.0,
                TokenPrivileges,
                (&mut state as *mut Privileges).cast(),
                size_of::<Privileges>() as u32,
                &mut bytes,
            )
        })?;
        if state.count as usize > CAPACITY
            || (bytes as usize) < 4 + state.count as usize * size_of::<LUID_AND_ATTRIBUTES>()
        {
            return Err(invalid("invalid live token privilege count"));
        }
        Ok(state)
    }

    pub fn state(&self) -> io::Result<Vec<(String, bool)>> {
        let state = self.read()?;
        state.entries[..state.count as usize]
            .iter()
            .map(|entry| Ok((name(entry)?, entry.Attributes & SE_PRIVILEGE_ENABLED != 0)))
            .collect()
    }
}

fn name(entry: &LUID_AND_ATTRIBUTES) -> io::Result<String> {
    let mut output = [0u16; 128];
    let mut len = output.len() as u32;
    // SAFETY: local LUID and sized writable UTF-16 output.
    check(unsafe { LookupPrivilegeNameW(null(), &entry.Luid, output.as_mut_ptr(), &mut len) })?;
    String::from_utf16(&output[..len as usize]).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_present_and_enabled_privileges_of_its_own_token() {
        let state = Token::current().unwrap().state().unwrap();
        assert!(
            state
                .iter()
                .any(|(name, _)| name == "SeChangeNotifyPrivilege")
        );
        assert!(
            state
                .iter()
                .all(|(name, _)| name.starts_with("Se") && name.ends_with("Privilege"))
        );
    }
}
