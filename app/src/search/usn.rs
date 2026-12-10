//! Reading what `FSCTL_ENUM_USN_DATA` and `FSCTL_READ_USN_JOURNAL` return (a cursor, then USN_RECORD_V2 records),
//! checked field by field, and what a failed journal read calls for.

/// USN_REASON_* (winioctl.h).
pub const CREATE: u32 = 0x100;
pub const DELETE: u32 = 0x200;
pub const RENAME_OLD: u32 = 0x1000;
pub const RENAME_NEW: u32 = 0x2000;

/// A file reference number's low 48 bits are its record number in the volume's file table.
pub const RECORD_MASK: u64 = 0x0000_ffff_ffff_ffff;
/// The root folder's record number.
pub const ROOT_RECORD: u64 = 5;
const HEADER: usize = 60;

#[derive(Debug, PartialEq)]
pub struct Record<'a> {
    /// Record numbers (sequence numbers removed).
    pub id: u64,
    pub parent: u64,
    pub reason: u32,
    pub attributes: u32,
    /// UTF-16 LE.
    pub name: &'a [u8],
}

#[cfg(target_os = "windows")]
impl Record<'_> {
    /// The name as an OS string (NTFS allows unpaired surrogates); `buf` is scratch space reused across records.
    pub fn name_os(&self, buf: &mut Vec<u16>) -> std::ffi::OsString {
        use std::os::windows::ffi::OsStringExt;
        buf.clear();
        buf.extend(crate::utf16_le(self.name));
        std::ffi::OsString::from_wide(buf)
    }
}

/// The cursor to continue from, and the version 2 records. `None` if the buffer does not add up.
pub fn records(buffer: &[u8]) -> Option<(u64, Vec<Record<'_>>)> {
    let cursor = u64::from_le_bytes(buffer.get(..8)?.try_into().ok()?);
    let mut rest = &buffer[8..];
    let mut out = Vec::new();
    while !rest.is_empty() {
        let u16_at = |r: &[u8], at: usize| Some(u16::from_le_bytes(r.get(at..at + 2)?.try_into().ok()?));
        let u32_at = |r: &[u8], at: usize| Some(u32::from_le_bytes(r.get(at..at + 4)?.try_into().ok()?));
        let u64_at = |r: &[u8], at: usize| Some(u64::from_le_bytes(r.get(at..at + 8)?.try_into().ok()?));
        let length = u32_at(rest, 0)? as usize;
        if length < 8 || length > rest.len() {
            return None;
        }
        let record = &rest[..length];
        rest = &rest[length..];
        if u16_at(record, 4)? != 2 {
            continue;
        }
        let (name_len, name_at) = (usize::from(u16_at(record, 56)?), usize::from(u16_at(record, 58)?));
        if name_at < HEADER || name_len % 2 != 0 {
            return None;
        }
        out.push(Record {
            id: u64_at(record, 8)? & RECORD_MASK,
            parent: u64_at(record, 16)? & RECORD_MASK,
            reason: u32_at(record, 40)?,
            attributes: u32_at(record, 52)?,
            name: record.get(name_at..name_at + name_len)?,
        });
    }
    Some((cursor, out))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fault {
    /// Changes were lost (the journal wrapped or was replaced): index the volume again.
    Rebuild,
    /// The volume has no change journal: index it once, without live updates.
    NoJournal,
    /// The volume cannot be read.
    Gone,
}

pub fn classify(code: u32) -> Fault {
    match code {
        // ERROR_INVALID_PARAMETER (the journal id changed), ERROR_JOURNAL_ENTRY_DELETED.
        87 | 1181 => Fault::Rebuild,
        // ERROR_INVALID_FUNCTION, ERROR_JOURNAL_DELETE_IN_PROGRESS, ERROR_JOURNAL_NOT_ACTIVE.
        1 | 1178 | 1179 => Fault::NoJournal,
        _ => Fault::Gone,
    }
}

/// A made-up record.
#[cfg(test)]
pub fn encode(id: u64, parent: u64, reason: u32, attributes: u32, name: &str) -> Vec<u8> {
    let wide: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let length = (HEADER + wide.len()).next_multiple_of(8);
    let mut r = vec![0u8; length];
    r[..4].copy_from_slice(&(length as u32).to_le_bytes());
    r[4..6].copy_from_slice(&2u16.to_le_bytes());
    // A sequence number in the top bits, as real references have.
    r[8..16].copy_from_slice(&(id | 3 << 48).to_le_bytes());
    r[16..24].copy_from_slice(&(parent | 1 << 48).to_le_bytes());
    r[40..44].copy_from_slice(&reason.to_le_bytes());
    r[52..56].copy_from_slice(&attributes.to_le_bytes());
    r[56..58].copy_from_slice(&(wide.len() as u16).to_le_bytes());
    r[58..60].copy_from_slice(&(HEADER as u16).to_le_bytes());
    r[HEADER..HEADER + wide.len()].copy_from_slice(&wide);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_records_and_rejects_bad_buffers() {
        let mut buffer = 99u64.to_le_bytes().to_vec();
        buffer.extend(encode(40, 5, CREATE, 0x10, "pebl-dir"));
        let mut other = encode(41, 40, DELETE, 0x20, "x");
        other[4] = 3; // a version this does not read is skipped
        buffer.extend(other);
        buffer.extend(encode(42, 40, DELETE, 0x20, "a.txt"));
        let (cursor, got) = records(&buffer).unwrap();
        assert_eq!(cursor, 99);
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].id, got[0].parent, got[0].reason, got[0].attributes), (40, 5, CREATE, 0x10));
        assert_eq!(got[1].name, "a.txt".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>());
        assert_eq!(records(&buffer[..8]).unwrap().1.len(), 0);
        assert!(records(&buffer[..4]).is_none());
        assert!(records(&buffer[..40]).is_none(), "cut record");
        for (at, value) in [(8, 4u32), (8, 100_000), (8 + 56, 3), (8 + 58, 10), (8 + 56, 4000)] {
            let mut bad = buffer.clone();
            let width = if at == 8 { 4 } else { 2 };
            bad[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
            assert!(records(&bad).is_none(), "offset {at} = {value}");
        }
    }

    #[test]
    fn journal_errors() {
        assert_eq!(classify(1181), Fault::Rebuild);
        assert_eq!(classify(87), Fault::Rebuild);
        assert_eq!(classify(1179), Fault::NoJournal);
        assert_eq!(classify(1178), Fault::NoJournal);
        assert_eq!(classify(21), Fault::Gone);
        assert_eq!(classify(5), Fault::Gone);
    }
}
