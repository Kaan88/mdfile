use std::io;
use windows::Win32::System::SystemInformation::{FIRMWARE_TABLE_PROVIDER, GetSystemFirmwareTable};

const EXPECTED: [u8; 16] = [
    0x06, 0xcd, 0xc3, 0x3f, 0xcb, 0xb8, 0xb6, 0x41, 0x87, 0xf8, 0x84, 0x84, 0x91, 0xb1, 0x28, 0xe4,
];

pub fn confirm_guest() -> io::Result<&'static str> {
    let provider = FIRMWARE_TABLE_PROVIDER(u32::from_be_bytes(*b"RSMB"));
    let size = unsafe { GetSystemFirmwareTable(provider, 0, None) };
    if !(8..=1_048_576).contains(&size) {
        return Err(wrong_guest());
    }
    let mut bytes = vec![0; size as usize];
    if unsafe { GetSystemFirmwareTable(provider, 0, Some(&mut bytes)) } != size
        || system_uuid(&bytes) != Some(&EXPECTED)
    {
        return Err(wrong_guest());
    }
    Ok("guest=mdfile-s1s2 uuid=3FC3CD06-B8CB-41B6-87F8-848491B128E4")
}

fn wrong_guest() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "expected the mdfile-s1s2 firmware UUID",
    )
}

// RawSMBIOSData begins with an eight-byte header. Type 1 stores the
// system UUID at offset eight, using SMBIOS 2.6+ GUID byte order.
fn system_uuid(bytes: &[u8]) -> Option<&[u8]> {
    let len = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?) as usize;
    let mut table = bytes.get(8..)?.get(..len)?;
    loop {
        let kind = *table.first()?;
        let length = *table.get(1)? as usize;
        if length < 4 || kind == 127 {
            return None;
        }
        let formatted = table.get(..length)?;
        if kind == 1 {
            return formatted.get(8..24);
        }
        let strings = table.get(length..)?;
        let end = strings.windows(2).position(|pair| pair == [0, 0])?;
        table = strings.get(end + 2..)?;
    }
}
