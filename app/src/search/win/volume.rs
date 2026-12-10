//! The three NTFS volume calls the helper makes, all read-only. Opening a volume needs administrator rights.

use super::pipe::{Handle, code, wide};
use crate::search::usn;
use windows::{
    Win32::{
        Foundation::GENERIC_READ,
        Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
        System::{
            IO::DeviceIoControl,
            Ioctl::{FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, MFT_ENUM_DATA_V0, READ_USN_JOURNAL_DATA_V0, USN_JOURNAL_DATA_V0},
        },
    },
    core::PCWSTR,
};

const BUFFER: usize = 64 * 1024;
const ERROR_HANDLE_EOF: u32 = 38;

pub fn open(letter: char) -> Result<Handle, u32> {
    let name = wide(&format!("\\\\.\\{letter}:"));
    unsafe { CreateFileW(PCWSTR(name.as_ptr()), GENERIC_READ.0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) }
        .map(Handle)
        .map_err(|e| code(&e))
}

/// One control call; returns the bytes written to `out`.
fn control<T>(volume: &Handle, operation: u32, input: Option<&T>, out: &mut [u64]) -> Result<usize, u32> {
    let mut returned = 0;
    // SAFETY: both buffers are live for the call and their sizes are theirs.
    unsafe {
        DeviceIoControl(
            volume.0,
            operation,
            input.map(|i| (i as *const T).cast()),
            input.map_or(0, |_| size_of::<T>() as u32),
            Some(out.as_mut_ptr().cast()),
            size_of_val(out) as u32,
            Some(&mut returned),
            None,
        )
    }
    .map_err(|e| code(&e))?;
    Ok(returned as usize)
}

fn bytes(buffer: &[u64], length: usize) -> &[u8] {
    // SAFETY: initialised u64s read as bytes, within their length.
    unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast(), length.min(size_of_val(buffer))) }
}

/// Where a volume's change journal stands.
#[derive(Clone, Copy)]
pub struct Journal {
    pub id: u64,
    pub next: i64,
}

pub fn journal(volume: &Handle) -> Result<Journal, u32> {
    let mut out = [0u64; size_of::<USN_JOURNAL_DATA_V0>() / 8];
    let n = control::<()>(volume, FSCTL_QUERY_USN_JOURNAL, None, &mut out)?;
    if n < size_of::<USN_JOURNAL_DATA_V0>() {
        return Err(87);
    }
    // SAFETY: the call filled the whole structure, which is made of integers.
    let data = unsafe { &*out.as_ptr().cast::<USN_JOURNAL_DATA_V0>() };
    Ok(Journal { id: data.UsnJournalID, next: data.NextUsn })
}

/// Every file record of the volume. `stop` is asked between buffers.
pub fn enumerate(volume: &Handle, mut each: impl FnMut(&usn::Record), stop: impl Fn() -> bool) -> Result<(), u32> {
    let mut from = MFT_ENUM_DATA_V0 { StartFileReferenceNumber: 0, LowUsn: 0, HighUsn: i64::MAX };
    let mut out = vec![0u64; BUFFER / 8];
    while !stop() {
        let n = match control(volume, FSCTL_ENUM_USN_DATA, Some(&from), &mut out) {
            Ok(n) => n,
            Err(ERROR_HANDLE_EOF) => return Ok(()),
            Err(e) => return Err(e),
        };
        let (next, records) = usn::records(bytes(&out, n)).ok_or(13u32)?;
        records.iter().for_each(&mut each);
        if next == from.StartFileReferenceNumber {
            return Ok(());
        }
        from.StartFileReferenceNumber = next;
    }
    Ok(())
}

/// Blocks until the journal holds something past `journal.next`, and returns that buffer (cursor, then records).
pub fn read(volume: &Handle, journal: Journal, out: &mut Vec<u64>) -> Result<usize, u32> {
    let ask = READ_USN_JOURNAL_DATA_V0 {
        StartUsn: journal.next,
        ReasonMask: usn::CREATE | usn::DELETE | usn::RENAME_OLD | usn::RENAME_NEW,
        ReturnOnlyOnClose: 0,
        // Wait for at least one matching record, looked for once a second inside the system. (Without the timeout the
        // call also returns for every write of the kinds filtered out.)
        Timeout: 1,
        BytesToWaitFor: 1,
        UsnJournalID: journal.id,
    };
    out.resize(BUFFER / 8, 0);
    control(volume, FSCTL_READ_USN_JOURNAL, Some(&ask), out)
}

pub fn as_bytes(buffer: &[u64], length: usize) -> &[u8] {
    bytes(buffer, length)
}
