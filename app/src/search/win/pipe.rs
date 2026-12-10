//! The named pipe between the app and the Full Drive helper, and the process checks both ends make. The helper creates
//! it: one instance, first instance only, no remote clients, readable and writable by the asking user alone.

use std::{
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, LocalFree, WAIT_OBJECT_0},
        Security::{
            Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
            GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        Storage::FileSystem::{CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_SHARE_NONE, FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile},
        System::{
            IO::{CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED},
            Pipes::{ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT},
            Threading::{CreateEventW, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForMultipleObjects, WaitForSingleObject},
        },
    },
    core::{PCWSTR, PWSTR},
};

/// A kernel handle, closed on drop.
pub struct Handle(pub HANDLE);
// SAFETY: kernel handles may be used from any thread.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// The Windows error code of a failed call.
pub fn code(e: &windows::core::Error) -> u32 {
    (e.code().0 as u32) & 0xffff
}

/// A process to wait on and ask about. Holding it keeps its id from being reused.
pub fn open_process(pid: u32) -> Result<Handle, u32> {
    unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.map(Handle).map_err(|e| code(&e))
}

/// Waits up to `ms` for a process (or event) to be signalled.
pub fn signalled(handle: &Handle, ms: u32) -> bool {
    unsafe { WaitForSingleObject(handle.0, ms) == WAIT_OBJECT_0 }
}

pub fn image_path(process: &Handle) -> Option<PathBuf> {
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    unsafe { QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut length) }.ok()?;
    Some(std::ffi::OsString::from_wide(&buffer[..length as usize]).into())
}

/// A process's token and its user's SID as text.
pub fn user(process: &Handle) -> Result<(Handle, String), u32> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process.0, TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_DUPLICATE, &mut token)
            .or_else(|_| OpenProcessToken(process.0, TOKEN_QUERY, &mut token))
            .map_err(|e| code(&e))?;
        let token = Handle(token);
        // TOKEN_USER followed by the SID it points to; u64s keep it aligned.
        let mut data = [0u64; 32];
        let mut length = 0;
        GetTokenInformation(token.0, TokenUser, Some(data.as_mut_ptr().cast()), size_of_val(&data) as u32, &mut length).map_err(|e| code(&e))?;
        let user = &*data.as_ptr().cast::<TOKEN_USER>();
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text).map_err(|e| code(&e))?;
        let sid = text.to_string().map_err(|_| 87u32);
        LocalFree(Some(HLOCAL(text.0.cast())));
        Ok((token, sid?))
    }
}

/// One end of the pipe. Reading and writing may happen on different threads at once.
pub struct Pipe {
    handle: Handle,
    read_done: Handle,
    write_done: Handle,
}

fn event() -> Result<Handle, u32> {
    unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map(Handle).map_err(|e| code(&e))
}

/// A write the other end does not take within this ends the connection.
const WRITE_TIMEOUT_MS: u32 = 10_000;

impl Pipe {
    fn wrap(handle: HANDLE) -> Result<Pipe, u32> {
        let handle = Handle(handle);
        Ok(Pipe { handle, read_done: event()?, write_done: event()? })
    }

    /// The helper's end. `sid` is the only user let in; the label lets that user's ordinary (medium integrity) process
    /// write to a pipe an elevated one made.
    pub fn server(name: &str, sid: &str) -> Result<Pipe, u32> {
        // Read (with its attributes and synchronize) and write data; not the right to create more instances.
        let sddl = wide(&format!("D:P(A;;0x12018b;;;{sid})S:(ML;;NW;;;ME)"));
        unsafe {
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut descriptor, None).map_err(|e| code(&e))?;
            let security = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor.0, bInheritHandle: false.into() };
            let name = wide(name);
            let handle = CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 * 1024,
                4 * 1024,
                0,
                Some(&security),
            );
            let error = windows::core::Error::from_thread();
            LocalFree(Some(HLOCAL(descriptor.0)));
            if handle.is_invalid() {
                return Err(code(&error));
            }
            Pipe::wrap(handle)
        }
    }

    /// Waits for process `client` to connect, turning any other away; gives up if `parent` exits or after `ms`.
    pub fn accept(&self, client: u32, parent: &Handle, ms: u32) -> bool {
        let begun = std::time::Instant::now();
        loop {
            let mut state = OVERLAPPED { hEvent: self.read_done.0, ..Default::default() };
            let connected = match unsafe { ConnectNamedPipe(self.handle.0, Some(&mut state)) } {
                Ok(()) => true,
                Err(e) if code(&e) == ERROR_PIPE_CONNECTED.0 => true,
                Err(e) if code(&e) == ERROR_IO_PENDING.0 => {
                    let left = ms.saturating_sub(begun.elapsed().as_millis() as u32);
                    let first = unsafe { WaitForMultipleObjects(&[self.read_done.0, parent.0], false, left) };
                    if first != WAIT_OBJECT_0 {
                        self.finish_cancelled(&mut state);
                        return false;
                    }
                    let mut n = 0;
                    unsafe { GetOverlappedResult(self.handle.0, &state, &mut n, true) }.is_ok()
                }
                Err(_) => false,
            };
            let mut pid = 0;
            if connected && unsafe { GetNamedPipeClientProcessId(self.handle.0, &mut pid) }.is_ok() && pid == client {
                return true;
            }
            unsafe {
                let _ = DisconnectNamedPipe(self.handle.0);
            }
            if begun.elapsed().as_millis() as u32 >= ms || signalled(parent, 0) {
                return false;
            }
        }
    }

    /// The app's end. The server may only learn who connected, not act as them.
    pub fn client(name: &str) -> Result<Pipe, u32> {
        let name = wide(name);
        let handle = unsafe {
            CreateFileW(PCWSTR(name.as_ptr()), (FILE_GENERIC_READ | FILE_WRITE_DATA).0, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, None)
        }
        .map_err(|e| code(&e))?;
        Pipe::wrap(handle)
    }

    #[cfg(test)]
    pub(super) fn raw(&self) -> HANDLE {
        self.handle.0
    }

    pub fn server_process(&self) -> Option<u32> {
        let mut pid = 0;
        unsafe { GetNamedPipeServerProcessId(self.handle.0, &mut pid) }.ok().map(|()| pid)
    }

    /// Cancels a pending operation and waits for it to let go of `state`.
    fn finish_cancelled(&self, state: &mut OVERLAPPED) {
        unsafe {
            let _ = CancelIoEx(self.handle.0, Some(state));
            let mut n = 0;
            let _ = GetOverlappedResult(self.handle.0, state, &mut n, true);
        }
    }

    pub fn read_exact(&self, mut buffer: &mut [u8]) -> bool {
        while !buffer.is_empty() {
            let mut state = OVERLAPPED { hEvent: self.read_done.0, ..Default::default() };
            let mut n = 0;
            unsafe {
                match ReadFile(self.handle.0, Some(buffer), None, Some(&mut state)) {
                    Err(e) if code(&e) != ERROR_IO_PENDING.0 => return false,
                    _ => {}
                }
                if GetOverlappedResult(self.handle.0, &state, &mut n, true).is_err() || n == 0 {
                    return false;
                }
            }
            buffer = &mut buffer[n as usize..];
        }
        true
    }

    pub fn write_all(&self, mut data: &[u8]) -> bool {
        while !data.is_empty() {
            let mut state = OVERLAPPED { hEvent: self.write_done.0, ..Default::default() };
            let mut n = 0;
            unsafe {
                match WriteFile(self.handle.0, Some(data), None, Some(&mut state)) {
                    Err(e) if code(&e) != ERROR_IO_PENDING.0 => return false,
                    _ => {}
                }
                if GetOverlappedResultEx(self.handle.0, &state, &mut n, WRITE_TIMEOUT_MS, false).is_err() {
                    self.finish_cancelled(&mut state);
                    return false;
                }
            }
            if n == 0 {
                return false;
            }
            data = &data[n as usize..];
        }
        true
    }

    /// The next frame, if its length is within `max`.
    pub fn read_frame(&self, max: u32) -> Option<(u8, Vec<u8>)> {
        let mut head = [0u8; 5];
        if !self.read_exact(&mut head) {
            return None;
        }
        let mut payload = vec![0; crate::search::proto::length(head, max)?];
        self.read_exact(&mut payload).then_some((head[0], payload))
    }
}

/// The path of this program, as processes report theirs.
pub fn same_program(other: &std::path::Path) -> bool {
    let lower = |p: &std::path::Path| p.as_os_str().encode_wide().map(|u| if (u16::from(b'A')..=u16::from(b'Z')).contains(&u) { u + 32 } else { u }).collect::<Vec<_>>();
    std::env::current_exe().is_ok_and(|mine| lower(&mine) == lower(other))
}
