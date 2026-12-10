//! One folder watch: an overlapped `ReadDirectoryChangesW` reporting to the engine's completion port.

use super::pipe::Handle;
use std::path::Path;
use windows::{
    Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW},
        System::IO::{CancelIoEx, CreateIoCompletionPort, OVERLAPPED},
    },
    core::HSTRING,
};

const WORDS: usize = 16 * 1024;

/// Opens a folder for watching (may block on a slow drive: not for the engine thread).
pub fn open(path: &Path) -> Option<isize> {
    unsafe {
        CreateFileW(&HSTRING::from(path.as_os_str()), FILE_LIST_DIRECTORY.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED, None).ok()
    }
    .map(|h| h.0 as isize)
}

pub struct Watch {
    handle: Handle,
    /// DWORD aligned, as the call requires. The system writes both while a read is pending.
    buffer: Box<[u32; WORDS]>,
    overlapped: Box<OVERLAPPED>,
    deep: bool,
}

impl Watch {
    /// Takes ownership of `handle` (from `open`) and ties it to `port` under `key`.
    pub fn new(handle: isize, port: HANDLE, key: usize, deep: bool) -> Option<Watch> {
        let watch = Watch { handle: Handle(HANDLE(handle as *mut _)), buffer: Box::new([0; WORDS]), overlapped: Box::default(), deep };
        unsafe { CreateIoCompletionPort(watch.handle.0, Some(port), key, 0) }.ok()?;
        Some(watch)
    }

    /// Starts the next read. After `true`, `self` must live until its completion arrives.
    pub fn arm(&mut self) -> bool {
        *self.overlapped = OVERLAPPED::default();
        // Names only: content writes do not change the index.
        unsafe {
            ReadDirectoryChangesW(self.handle.0, self.buffer.as_mut_ptr().cast(), (WORDS * 4) as u32, self.deep, FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME, None, Some(&mut *self.overlapped), None)
        }
        .is_ok()
    }

    /// The first `length` bytes of a completed read.
    pub fn bytes(&self, length: usize) -> &[u8] {
        // SAFETY: the buffer is initialised and no read is pending.
        unsafe { std::slice::from_raw_parts(self.buffer.as_ptr().cast(), length.min(WORDS * 4)) }
    }

    /// Asks the pending read to end; `false` if there is none to wait for.
    pub fn cancel(&self) -> bool {
        unsafe { CancelIoEx(self.handle.0, Some(&*self.overlapped)) }.is_ok()
    }
}

