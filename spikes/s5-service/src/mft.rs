// NTFS geometry, mapping pairs, update sequences and MFT layout adapted from
// ref/sprawl/crates/sprawl-core/src/mft.rs at ca0a33f8a9a8c29ec60eafc5af659a3b96a73ed6.
// See README.md for provenance. The link parser and index are specific to S5.
use crate::{
    memory::{LiveMemory, is_limit},
    win::{Handle, invalid},
};
use std::io;
use windows_sys::Win32::System::Ioctl::FSCTL_GET_NTFS_FILE_RECORD;

const AT_ATTRIBUTE_LIST: u32 = 0x20;
const AT_FILE_NAME: u32 = 0x30;
const AT_DATA: u32 = 0x80;
const AT_END: u32 = u32::MAX;
// NTFS v3's USA uses a 512-byte stride even when BPB BytesPerSector is larger.
const USA_STRIDE: usize = 512;
pub const FRN_MASK: u64 = 0x0000_ffff_ffff_ffff;

fn u16le(b: &[u8], o: usize) -> Option<u16> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}
fn u32le(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn u64le(b: &[u8], o: usize) -> Option<u64> {
    b.get(o..o + 8)
        .map(|s| u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

// -------------------------------------------------------------------- boot sector

/// The parts of the NTFS boot sector the reader needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootSector {
    pub bytes_per_sector: u32,
    pub cluster_size: u64,
    /// First cluster of the MFT.
    pub mft_lcn: u64,
    /// Bytes per FILE record (normally 1024, 4096 on some 4K-native disks).
    pub record_size: u32,
    pub total_sectors: u64,
}

pub fn parse_boot(b: &[u8]) -> Option<BootSector> {
    if b.get(3..11)? != b"NTFS    " {
        return None;
    }
    let bps = u32::from(u16le(b, 0x0B)?);
    if !bps.is_power_of_two() || !(256..=4096).contains(&bps) {
        return None;
    }
    let spc_raw = *b.get(0x0D)?;
    // Values above 0x80 mean 2^(256 - v) sectors (for clusters of 128 KB and more).
    let spc: u64 = if spc_raw <= 0x80 {
        u64::from(spc_raw)
    } else {
        1u64 << (256 - u32::from(spc_raw)).min(31)
    };
    // a power of two, as NTFS makes them, and at most 2 MB (its largest cluster): a crafted
    // value can't size a read past the buffers (Fable core review P3-1)
    if spc == 0 || !spc.is_power_of_two() {
        return None;
    }
    let cluster_size = u64::from(bps) * spc;
    if cluster_size > 2 << 20 {
        return None;
    }
    let mft_lcn = u64le(b, 0x30)?;
    let cpr = *b.get(0x40)? as i8;
    let record_size: u64 = if cpr > 0 {
        cpr as u64 * cluster_size
    } else {
        1u64 << u32::from(cpr.unsigned_abs()).min(31)
    };
    if !record_size.is_power_of_two() || !(256..=65536).contains(&record_size) {
        return None;
    }
    Some(BootSector {
        bytes_per_sector: bps,
        cluster_size,
        mft_lcn,
        record_size: record_size as u32,
        total_sectors: u64le(b, 0x28)?,
    })
}

// -------------------------------------------------------------------- runlists

/// One extent of a non-resident attribute: `len` clusters at virtual cluster `vcn` live at
/// logical cluster `lcn` (None: a sparse hole).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub vcn: u64,
    pub lcn: Option<u64>,
    pub len: u64,
}

/// Decode a mapping-pairs array. `start_vcn` is the attribute's lowest VCN.
pub fn decode_runlist(b: &[u8], start_vcn: u64) -> Option<Vec<Run>> {
    let mut runs = Vec::new();
    let mut i = 0usize;
    let mut lcn: i64 = 0;
    let mut vcn = start_vcn;
    while i < b.len() {
        let h = b[i];
        if h == 0 {
            break;
        }
        let ls = usize::from(h & 0x0F);
        let os = usize::from(h >> 4);
        i += 1;
        if ls == 0 || ls > 8 || os > 8 || i + ls + os > b.len() {
            return None;
        }
        let mut len: u64 = 0;
        for k in 0..ls {
            len |= u64::from(b[i + k]) << (8 * k);
        }
        i += ls;
        if os == 0 {
            runs.push(Run {
                vcn,
                lcn: None,
                len,
            });
        } else {
            let mut delta: i64 = 0;
            for k in 0..os {
                delta |= i64::from(b[i + k]) << (8 * k);
            }
            if os < 8 && b[i + os - 1] & 0x80 != 0 {
                delta -= 1i64 << (8 * os); // sign-extend
            }
            lcn = lcn.checked_add(delta)?;
            if lcn < 0 {
                return None;
            }
            runs.push(Run {
                vcn,
                lcn: Some(lcn as u64),
                len,
            });
        }
        i += os;
        vcn = vcn.checked_add(len)?;
    }
    Some(runs)
}

/// Where virtual cluster `vcn` is: (lcn or None for sparse, clusters left in that run).
fn map_vcn(runs: &[Run], vcn: u64) -> Option<(Option<u64>, u64)> {
    let i = runs.partition_point(|r| r.vcn + r.len <= vcn);
    let r = runs.get(i)?;
    if vcn < r.vcn {
        return None;
    }
    let skip = vcn - r.vcn;
    let lcn = match r.lcn {
        Some(l) => Some(l.checked_add(skip)?),
        None => None,
    };
    Some((lcn, r.len - skip))
}

// -------------------------------------------------------------------- FILE records

/// Undo the update-sequence protection: the last two bytes of every 512-byte block were
/// replaced by the update sequence number when written; check and restore them.
pub fn apply_fixups(rec: &mut [u8]) -> bool {
    let Some((off, count)) = update_sequence(rec) else {
        return false;
    };
    let usn = [rec[off], rec[off + 1]];
    // Validate every stride before mutating any of the tails.
    if (1..count).any(|i| rec[i * USA_STRIDE - 2..i * USA_STRIDE] != usn) {
        return false;
    }
    for i in 1..count {
        let end = i * USA_STRIDE;
        rec.copy_within(off + 2 * i..off + 2 * i + 2, end - 2);
    }
    true
}

fn update_sequence(rec: &[u8]) -> Option<(usize, usize)> {
    let off = usize::from(u16le(rec, 4)?);
    let count = usize::from(u16le(rec, 6)?);
    let first_attr = usize::from(u16le(rec, 0x14)?);
    (count >= 2
        && (count - 1) * USA_STRIDE == rec.len()
        && off >= 0x28
        && off % 2 == 0
        && off + count * 2 <= first_attr.min(USA_STRIDE - 2))
    .then_some((off, count))
}

fn validate_live_attributes(rec: &[u8]) -> io::Result<()> {
    let mut offset = usize::from(u16le(rec, 0x14).unwrap());
    let used = u32le(rec, 0x18).unwrap() as usize;
    if used <= rec.len() && offset >= 0x28 && offset.is_multiple_of(8) {
        while offset + 4 <= used {
            if u32le(rec, offset) == Some(AT_END) {
                return Ok(());
            }
            let len = u32le(rec, offset + 4).unwrap_or(0) as usize;
            if len < 16 || !len.is_multiple_of(8) || offset + len > used {
                break;
            }
            offset += len;
        }
    }
    Err(invalid("invalid live FILE attribute bounds"))
}

/// Iterator over a FILE record's attributes: (type, the attribute's bytes).
struct Attrs<'a> {
    rec: &'a [u8],
    off: usize,
    end: usize,
}

fn attributes(rec: &[u8]) -> Attrs<'_> {
    let off = u16le(rec, 0x14).map_or(usize::MAX, usize::from);
    let end = u32le(rec, 0x18).map_or(0, |u| (u as usize).min(rec.len()));
    Attrs { rec, off, end }
}

impl<'a> Iterator for Attrs<'a> {
    type Item = (u32, &'a [u8]);
    fn next(&mut self) -> Option<Self::Item> {
        if self.off.checked_add(16)? > self.end {
            return None;
        }
        let t = u32le(self.rec, self.off)?;
        if t == AT_END {
            return None;
        }
        let len = u32le(self.rec, self.off + 4)? as usize;
        if len < 16 || self.off + len > self.end {
            return None;
        }
        let a = &self.rec[self.off..self.off + len];
        self.off += len;
        Some((t, a))
    }
}

fn attr_name_len(a: &[u8]) -> u8 {
    a.get(9).copied().unwrap_or(0)
}
fn is_non_resident(a: &[u8]) -> bool {
    a.get(8).copied().unwrap_or(0) != 0
}
fn resident_value(a: &[u8]) -> Option<&[u8]> {
    let len = u32le(a, 0x10)? as usize;
    let off = usize::from(u16le(a, 0x14)?);
    a.get(off..off.checked_add(len)?)
}
fn runlist_of(a: &[u8]) -> Option<Vec<Run>> {
    let start = u64le(a, 0x10)?;
    let off = usize::from(u16le(a, 0x20)?);
    decode_runlist(a.get(off..)?, start)
}

/// Sector-aligned heap buffer (unbuffered I/O needs aligned memory).
struct AlignedBuf {
    ptr: std::ptr::NonNull<u8>,
    len: usize,
}
// SAFETY: owns its allocation exclusively.
unsafe impl Send for AlignedBuf {}
impl AlignedBuf {
    fn new(len: usize) -> Self {
        let layout = std::alloc::Layout::from_size_align(len.max(4096), 4096).expect("layout");
        // SAFETY: non-zero size.
        let p = unsafe { std::alloc::alloc_zeroed(layout) };
        AlignedBuf {
            ptr: std::ptr::NonNull::new(p)
                .unwrap_or_else(|| std::alloc::handle_alloc_error(layout)),
            len: len.max(4096),
        }
    }
}
impl std::ops::Deref for AlignedBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: valid for `len` bytes, initialised (zeroed at allocation).
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}
impl std::ops::DerefMut for AlignedBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, uniquely borrowed.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}
impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY: same layout as allocated.
        unsafe {
            std::alloc::dealloc(
                self.ptr.as_ptr(),
                std::alloc::Layout::from_size_align_unchecked(self.len, 4096),
            )
        };
    }
}

/// The MFT's own extents and size, from record 0.
fn mft_layout(vol: &Handle, boot: &BootSector, memory: LiveMemory) -> io::Result<(Vec<Run>, u64)> {
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
    let rs = boot.record_size as usize;
    let read_len = rs.div_ceil(4096) * 4096;
    let mut buf = AlignedBuf::new(read_len);
    vol.read_at(
        boot.mft_lcn
            .checked_mul(boot.cluster_size)
            .ok_or_else(|| bad("MFT out of range"))?,
        &mut buf[..read_len],
    )?;
    let rec = &mut buf[..rs];
    if rec.get(0..4) != Some(b"FILE") || !apply_fixups(rec) {
        return Err(bad("MFT record 0 is damaged"));
    }
    let mut runs: Vec<Run> = Vec::new();
    let mut size = None;
    // (lowest VCN, record) of each extension record holding part of $MFT's unnamed $DATA
    let mut ext: Vec<(u64, u64)> = Vec::new();
    for (t, a) in attributes(rec) {
        if t == AT_DATA && attr_name_len(a) == 0 && is_non_resident(a) {
            if u64le(a, 0x10) == Some(0) {
                size = valid_size(a);
            }
            runs.extend(runlist_of(a).ok_or_else(|| bad("bad MFT runlist"))?);
        } else if t == AT_ATTRIBUTE_LIST {
            // A heavily fragmented $MFT keeps its attribute list in clusters of its own
            // (non-resident): read them from the volume first.
            let owned;
            let v: &[u8] = if is_non_resident(a) {
                owned = read_nonresident(vol, a, boot.cluster_size, memory).map_err(|error| {
                    if is_limit(&error) {
                        error
                    } else {
                        bad(&format!(
                            "$MFT's $ATTRIBUTE_LIST couldn't be read ({error})"
                        ))
                    }
                })?;
                &owned
            } else {
                resident_value(a).ok_or_else(|| bad("bad $ATTRIBUTE_LIST"))?
            };
            let mut o = 0usize;
            while o + 0x1A <= v.len() {
                let (ty, len) = (
                    u32le(v, o).unwrap_or(0),
                    usize::from(u16le(v, o + 4).unwrap_or(0)),
                );
                if len == 0 {
                    break;
                }
                let r = u64le(v, o + 0x10).unwrap_or(0) & FRN_MASK;
                let low = u64le(v, o + 0x08).unwrap_or(0);
                if ty == AT_DATA
                    && v.get(o + 6) == Some(&0)
                    && r != 0
                    && !ext.iter().any(|e| e.1 == r)
                {
                    ext.push((low, r));
                }
                o += len;
            }
        }
    }
    // Extension records of $MFT hold the rest of its runlist, in VCN order: each one lies in
    // the part of the MFT the runs read so far describe.
    ext.sort_unstable();
    for (_, r) in ext {
        runs.sort_by_key(|r| r.vcn);
        let byte = r
            .checked_mul(rs as u64)
            .ok_or_else(|| bad("MFT extension record out of range"))?;
        let (Some(lcn), _) = map_vcn(&runs, byte / boot.cluster_size)
            .ok_or_else(|| bad("MFT extension record out of range"))?
        else {
            return Err(bad("MFT extension record in a hole"));
        };
        let disk = lcn
            .checked_mul(boot.cluster_size)
            .and_then(|d| d.checked_add(byte % boot.cluster_size))
            .ok_or_else(|| bad("MFT extension record out of range"))?;
        let aligned = disk / 4096 * 4096;
        let mut b = AlignedBuf::new(read_len + 4096);
        vol.read_at(aligned, &mut b[..read_len + 4096])?;
        let s = (disk - aligned) as usize;
        let rec = &mut b[s..s + rs];
        if rec.get(0..4) != Some(b"FILE") || !apply_fixups(rec) {
            return Err(bad("MFT extension record is damaged"));
        }
        for (t, a) in attributes(rec) {
            if t == AT_DATA && attr_name_len(a) == 0 && is_non_resident(a) {
                if u64le(a, 0x10) == Some(0) {
                    size = valid_size(a);
                }
                runs.extend(runlist_of(a).ok_or_else(|| bad("bad MFT runlist"))?);
            }
        }
    }
    runs.sort_by_key(|r| r.vcn);
    let size = size.ok_or_else(|| bad("no $DATA in MFT record 0"))?;
    // no larger than the volume (a crafted size can't size the index: Fable core review P3-1)
    if size
        > boot
            .total_sectors
            .saturating_mul(u64::from(boot.bytes_per_sector))
    {
        return Err(bad("the MFT is larger than the volume"));
    }
    covers(&runs, size.div_ceil(boot.cluster_size)).map_err(|m| bad(m))?;
    Ok((runs, size))
}

/// A non-resident attribute's size up to its initialized part (`min(0x30, 0x38)`): past the
/// valid data length the clusters hold stale disk content, perhaps old records (Fable core
/// review P3-2).
fn valid_size(a: &[u8]) -> Option<u64> {
    let size = u64le(a, 0x30)?;
    Some(u64le(a, 0x38).map_or(size, |v| v.min(size)))
}

/// The runs (sorted) cover VCN 0 to `clusters` with no gap or overlap: a missed extent would
/// give a smaller tree, where the read should fail and the folder walk be used (Fable 1.0.4-1.0.5
/// P3-8).
fn covers(runs: &[Run], clusters: u64) -> Result<(), &'static str> {
    let mut at = 0u64;
    for r in runs {
        if r.vcn != at {
            return Err(if r.vcn < at {
                "the MFT's runlist overlaps itself"
            } else {
                "the MFT's runlist has a gap"
            });
        }
        at = at
            .checked_add(r.len)
            .ok_or("the MFT's runlist is out of range")?;
    }
    if at < clusters {
        return Err("the MFT's runlist is shorter than the MFT");
    }
    Ok(())
}

/// The value of a non-resident attribute, read from the volume through its runlist (at most
/// 16 MB: an attribute list is far smaller).
fn read_nonresident(
    vol: &Handle,
    a: &[u8],
    cluster: u64,
    memory: LiveMemory,
) -> io::Result<Vec<u8>> {
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
    if u64le(a, 0x10) != Some(0) {
        return Err(bad("the attribute starts past VCN 0"));
    }
    let real = u64le(a, 0x30).ok_or_else(|| bad("no size"))?;
    if real > 16 << 20 {
        return Err(bad("too big"));
    }
    let runs = runlist_of(a).ok_or_else(|| bad("bad runlist"))?;
    let clusters = real.div_ceil(cluster);
    memory.require(
        "live MFT attribute list",
        ((clusters * cluster).max(cluster) + real) as usize,
    )?;
    let mut buf = AlignedBuf::new((clusters * cluster).max(cluster) as usize);
    let mut at = 0u64;
    for run in runs {
        if at >= clusters {
            break;
        }
        if run.vcn != at {
            return Err(bad("runlist out of order"));
        }
        let n = run.len.min(clusters - at);
        let dst = &mut buf[(at * cluster) as usize..((at + n) * cluster) as usize];
        match run.lcn {
            Some(l) => vol.read_at(
                l.checked_mul(cluster)
                    .ok_or_else(|| bad("run out of range"))?,
                dst,
            )?,
            None => dst.fill(0),
        }
        at += n;
    }
    if at < clusters {
        return Err(bad("runlist too short"));
    }
    Ok(buf[..real as usize].to_vec())
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Link {
    pub parent: u64,
    pub namespace: u8,
    pub name: Box<[u16]>,
}

struct Names {
    id: u64,
    base: u64,
    links: Vec<Link>,
}

pub(crate) fn indexed_namespace(namespace: u8) -> bool {
    matches!(namespace, 0 | 1 | 3) // POSIX, Win32 and Win32+DOS; omit DOS-only aliases.
}

// A name is a (parent FRN, namespace, UTF-16 name) tuple. In particular, two names
// in the same namespace still belong to the same file, and may share a parent.
fn names(record: &mut [u8], slot: u64, from_kernel: bool) -> io::Result<Option<Names>> {
    if record.get(..4) != Some(b"FILE") || u16le(record, 0x16).unwrap_or(0) & 1 == 0 {
        return Ok(None);
    }
    if from_kernel {
        // NTFS already restored the tails in its cached reply. A data word can
        // equal the saved USA tag by coincidence, so leave all tails intact.
        validate_live_attributes(record)?;
    } else if !apply_fixups(record) {
        return Err(invalid(
            "in-use raw FILE record has invalid update sequence",
        ));
    }
    let id = slot | (u64::from(u16le(record, 0x10).unwrap()) << 48);
    let base = u64le(record, 0x20).unwrap();
    let mut links = Vec::new();
    for (kind, attr) in attributes(record) {
        if kind != AT_FILE_NAME {
            continue;
        }
        let value = resident_value(attr)
            .filter(|_| !is_non_resident(attr))
            .ok_or_else(|| invalid("invalid resident FILE_NAME attribute"))?;
        let count = usize::from(
            *value
                .get(64)
                .ok_or_else(|| invalid("short FILE_NAME header"))?,
        );
        let name = value
            .get(66..66 + 2 * count)
            .ok_or_else(|| invalid("short FILE_NAME attribute"))?;
        let namespace = value[65];
        if count == 0 || namespace > 3 {
            return Err(invalid("invalid FILE_NAME namespace or length"));
        }
        if !indexed_namespace(namespace) {
            continue;
        }
        links.push(Link {
            parent: u64le(value, 0).unwrap(),
            namespace,
            name: name
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect(),
        });
    }
    Ok(Some(Names { id, base, links }))
}

pub type Files = std::collections::BTreeMap<u64, Vec<Link>>;

pub struct Mft<'a> {
    volume: &'a Handle,
    boot: BootSector,
    runs: Vec<Run>,
    bytes: u64,
}

impl<'a> Mft<'a> {
    pub fn record_count(&self) -> u64 {
        self.bytes / u64::from(self.boot.record_size)
    }

    pub fn open(volume: &'a Handle, memory: LiveMemory) -> io::Result<Self> {
        let mut sector = AlignedBuf::new(4096);
        volume.read_at(0, &mut sector)?;
        let boot = parse_boot(&sector).ok_or_else(|| invalid("invalid NTFS boot sector"))?;
        let (runs, bytes) = mft_layout(volume, &boot, memory)?;
        let clusters = boot
            .total_sectors
            .saturating_mul(u64::from(boot.bytes_per_sector))
            / boot.cluster_size;
        if runs.iter().any(|r| {
            r.len == 0
                || r.lcn
                    .is_some_and(|l| l.checked_add(r.len).is_none_or(|end| end > clusters))
        }) {
            return Err(invalid("MFT extent outside the volume"));
        }
        Ok(Self {
            volume,
            boot,
            runs,
            bytes,
        })
    }

    fn read(&self, start: u64, buffer: &mut [u8]) -> io::Result<()> {
        let cluster = self.boot.cluster_size;
        let mut at = 0;
        while at < buffer.len() {
            let (lcn, left) = map_vcn(&self.runs, (start + at as u64) / cluster)
                .ok_or_else(|| invalid("incomplete MFT extent map"))?;
            let len = (left * cluster).min((buffer.len() - at) as u64) as usize;
            let dst = &mut buffer[at..at + len];
            match lcn {
                Some(lcn) => self.volume.read_at(lcn * cluster, dst)?,
                None => dst.fill(0),
            }
            at += len;
        }
        Ok(())
    }

    pub fn scan(
        &self,
        memory: LiveMemory,
        cancelled: impl Fn() -> bool,
        report_quarantine: impl Fn(u64, &io::Error),
    ) -> io::Result<Files> {
        let size = self.boot.record_size as usize;
        let cluster = self.boot.cluster_size;
        let chunk = (8u64 << 20).max(cluster).max(size as u64);
        memory.require("raw MFT scan buffer", chunk as usize)?;
        let mut buffer = AlignedBuf::new(chunk as usize);
        let mut files = Files::new();
        let mut extensions = Vec::new();
        let mut quarantined = std::collections::BTreeSet::new();
        for offset in (0..self.bytes).step_by(chunk as usize) {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let len = (self.bytes - offset).min(chunk);
            // Charge for FILE entries, decoded names and the pending extension rows.
            memory.require("raw MFT file map", 3 * len as usize)?;
            self.read(
                offset,
                &mut buffer[..(len.div_ceil(cluster) * cluster) as usize],
            )?;
            for (i, record) in buffer[..len as usize].chunks_exact_mut(size).enumerate() {
                let slot = offset / size as u64 + i as u64;
                let row = match names(record, slot, false) {
                    Ok(Some(row)) => row,
                    Ok(None) => continue,
                    Err(e) => {
                        // A damaged extension makes its base file's set of names incomplete.
                        let base = u64le(record, 0x20).unwrap_or(0);
                        let id = if base != 0 {
                            base
                        } else {
                            slot | (u64::from(u16le(record, 0x10).unwrap_or(0)) << 48)
                        };
                        if quarantined.insert(id) {
                            report_quarantine(id, &e);
                        }
                        continue;
                    }
                };
                if row.base == 0 {
                    files.insert(row.id, row.links);
                } else if !row.links.is_empty() {
                    extensions.push(row);
                }
            }
        }
        for row in extensions {
            if let Some(base) = files.get_mut(&row.base) {
                if row.links.len() > base.capacity() - base.len() {
                    memory.require(
                        "raw MFT extension links",
                        2 * (base.len() + row.links.len()) * std::mem::size_of::<Link>(),
                    )?;
                }
                base.extend(row.links);
            }
        }
        files.retain(|_, links| {
            links.sort_unstable();
            links.dedup();
            !links.is_empty()
        });
        for id in quarantined {
            memory.require("raw MFT quarantine entries", 1024)?;
            files.insert(id, Vec::new());
        }
        memory.require("raw MFT file map", 0)?;
        Ok(files)
    }

    fn live_record(&self, id: u64, buffer: &mut [u8]) -> io::Result<bool> {
        let slot = id & FRN_MASK;
        let n = match self
            .volume
            .ioctl(FSCTL_GET_NTFS_FILE_RECORD, &slot.to_le_bytes(), buffer)
        {
            // ERROR_HANDLE_EOF can mean that the requested record is outside the table.
            Err(e) if e.raw_os_error() == Some(38) => return Ok(false),
            result => result?,
        };
        let rs = self.boot.record_size as usize;
        if !matches_live_reply(id, rs, &buffer[..n])? {
            return Ok(false);
        }
        buffer.copy_within(12..12 + rs, 0);
        Ok(true)
    }

    /// Re-read the complete set of names of a changed file, including extension records.
    /// A deleted file or a reused MFT slot has no names under the old sequence number.
    pub fn links(&self, id: u64, buffer: &mut [u8], memory: LiveMemory) -> io::Result<Vec<Link>> {
        let rs = self.boot.record_size as usize;
        if !self.live_record(id, buffer)? {
            return Ok(Vec::new());
        }
        let record = &mut buffer[..rs];
        let Some(mut current) = names(record, id & FRN_MASK, true)? else {
            return Ok(Vec::new());
        };
        if current.id != id || current.base != 0 {
            return Ok(Vec::new());
        }
        let mut extensions = Vec::new();
        for (kind, attr) in attributes(record) {
            if kind != AT_ATTRIBUTE_LIST {
                continue;
            }
            let owned;
            let value = if is_non_resident(attr) {
                owned = read_nonresident(self.volume, attr, self.boot.cluster_size, memory)?;
                &owned
            } else {
                resident_value(attr).ok_or_else(|| invalid("invalid FILE attribute list"))?
            };
            let mut rest = value;
            while rest.len() >= 26 {
                let len = usize::from(u16le(rest, 4).unwrap());
                if len < 26 || len > rest.len() {
                    return Err(invalid("invalid attribute list entry"));
                }
                let ext = u64le(rest, 16).unwrap();
                if u32le(rest, 0) == Some(AT_FILE_NAME) && ext != id {
                    if extensions.len() == extensions.capacity() {
                        memory.require(
                            "live MFT extension references",
                            2 * extensions.capacity().max(4) * std::mem::size_of::<u64>(),
                        )?;
                    }
                    extensions.push(ext);
                }
                rest = &rest[len..];
            }
        }
        extensions.sort_unstable();
        extensions.dedup();
        for ext in extensions {
            if !self.live_record(ext, buffer)? {
                return Err(invalid("missing FILE extension"));
            }
            let row = names(&mut buffer[..rs], ext & FRN_MASK, true)?
                .filter(|row| row.id == ext && row.base == id)
                .ok_or_else(|| invalid("stale FILE extension"))?;
            if row.links.len() > current.links.capacity() - current.links.len() {
                memory.require(
                    "live MFT extension links",
                    2 * (current.links.len() + row.links.len()) * std::mem::size_of::<Link>(),
                )?;
            }
            current.links.extend(row.links);
        }
        current.links.sort_unstable();
        current.links.dedup();
        Ok(current.links)
    }

    pub fn record_buffer(&self) -> Vec<u8> {
        vec![0; self.boot.record_size as usize + 16]
    }
}

fn matches_live_reply(id: u64, record_size: usize, reply: &[u8]) -> io::Result<bool> {
    let returned = u64le(reply, 0).ok_or_else(|| invalid("short FILE record reply"))?;
    // This FSCTL returns the nearest in-use slot at or below the requested slot.
    if returned & FRN_MASK != id & FRN_MASK {
        return Ok(false);
    }
    if u32le(reply, 8) != Some(record_size as u32) || reply.len() < 12 + record_size {
        return Err(invalid("short FILE record reply"));
    }
    // The API selects by slot. Check the record header's sequence before interpreting
    // any attributes or fixups. USN may still contain events for an older use of this slot.
    let record = &reply[12..12 + record_size];
    if u16le(record, 0x10) != Some((id >> 48) as u16) {
        return Ok(false);
    }
    if record.get(..4) != Some(b"FILE") || u32le(record, 0x1c) != Some(record_size as u32) {
        return Err(invalid("invalid cached FILE header or allocated size"));
    }
    // Check the NTFS 3.1 header's low record number when present. Older header
    // layouts may omit it. The full returned slot is checked above in all cases.
    if u16le(record, 4).is_some_and(|off| off >= 0x30)
        && u32le(record, 0x2c).is_some_and(|n| n != 0 && n != id as u32)
    {
        return Err(invalid(
            "cached FILE header record number differs from returned slot",
        ));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tagged_record(bytes: usize) -> Vec<u8> {
        let mut row = vec![0; bytes];
        row[..4].copy_from_slice(b"FILE");
        row[4] = 48;
        row[6] = (bytes / USA_STRIDE + 1) as u8;
        row[0x10] = 0x51;
        row[0x14] = 80;
        row[0x16] = 1;
        row[0x18] = 88;
        row[0x1c..0x20].copy_from_slice(&(bytes as u32).to_le_bytes());
        row[48..50].copy_from_slice(&[0x34, 0x12]);
        row[80..84].copy_from_slice(&AT_END.to_le_bytes());
        for stride in (USA_STRIDE..=bytes).step_by(USA_STRIDE) {
            row[stride - 2..stride].copy_from_slice(&[0x34, 0x12]);
        }
        row
    }

    #[test]
    fn raw_and_cached_fixups_for_1024_and_4096_byte_file_records() {
        for size in [1024, 4096] {
            let mut raw = tagged_record(size);
            assert!(names(&mut raw, 21, false).unwrap().is_some());
            let mut cache = raw.clone();
            cache[size - 2] = 42; // Modified since the USA was last written.
            assert!(names(&mut cache, 21, true).unwrap().is_some());
            assert!(names(&mut cache, 21, false).is_err());
            let mut torn = tagged_record(size);
            torn[size - 2] = 42;
            let before = torn.clone();
            assert!(!apply_fixups(&mut torn));
            assert_eq!(torn, before);
            assert!(names(&mut torn, 21, false).is_err());
            assert!(names(&mut torn, 21, true).unwrap().is_some());
            assert_eq!(torn, before); // One restored word happens to equal the tag.
        }
    }

    #[test]
    fn rejects_lower_slots_and_obsolete_sequences_before_usa() {
        // One slot repeatedly recycled between these sequences in the run's event log.
        let old = 0x004e_0000_0051_2cd4u64;
        let current = 0x0051_0000_0051_2cd4u64;
        let mut row = tagged_record(1024);
        row[0x2c..0x30].copy_from_slice(&(current as u32).to_le_bytes());
        let mut reply = Vec::new();
        reply.extend_from_slice(&(current & FRN_MASK).to_le_bytes());
        reply.extend_from_slice(&1024u32.to_le_bytes());
        reply.extend(row);
        assert!(!matches_live_reply(old, 1024, &reply).unwrap());
        assert!(!matches_live_reply(current + 1, 1024, &reply).unwrap());
        assert!(matches_live_reply(current, 1024, &reply).unwrap());
        reply[12 + 0x2c] ^= 1;
        assert!(matches_live_reply(current, 1024, &reply).is_err());
    }

    #[test]
    fn keeps_long_links_including_win32_plus_dos_and_discards_dos_only() {
        let mut record = [0u8; 1024];
        record[..4].copy_from_slice(b"FILE");
        record[4] = 48;
        record[6] = 3;
        record[0x10] = 7;
        record[0x14] = 56;
        record[0x16] = 1;
        record[0x18..0x1c].copy_from_slice(&512u32.to_le_bytes());
        for (i, (parent, namespace, name)) in
            [(5u64, 1, b'a'), (6, 3, b'b'), (5, 2, b'A'), (6, 0, b'c')]
                .into_iter()
                .enumerate()
        {
            let a = 56 + i * 96;
            record[a] = AT_FILE_NAME as u8;
            record[a + 4] = 96;
            record[a + 16] = 68;
            record[a + 20] = 24;
            let v = a + 24;
            record[v..v + 8].copy_from_slice(&parent.to_le_bytes());
            record[v + 64] = 1;
            record[v + 65] = namespace;
            record[v + 66] = name;
        }
        let result = names(&mut record, 21, false).unwrap().unwrap();
        assert_eq!(result.id, (7 << 48) | 21);
        assert_eq!(
            result
                .links
                .iter()
                .map(|row| (row.parent, row.namespace, row.name[0]))
                .collect::<Vec<_>>(),
            [(5, 1, 97), (6, 3, 98), (6, 0, 99)]
        );
    }
}
