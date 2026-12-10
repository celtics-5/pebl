//! The app's side of Full Drive: launching the helper (elevated), connecting to it and checking it is the process
//! that was launched. Everything happens on this connection's own threads; the UI thread only drops messages in a queue.

use super::pipe::{self, Handle, Pipe};
use crate::search::proto::{self, Request, Response};
use std::{
    sync::{
        Arc,
        mpsc::{Sender, channel},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::HWND,
        System::{
            Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateGuid, CoInitializeEx},
            Threading::GetProcessId,
        },
        UI::{
            Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::SW_HIDE,
        },
    },
    core::{PCWSTR, w},
};

const CONNECT: Duration = Duration::from_secs(30);
const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_PIPE_BUSY: u32 = 231;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_TIMEOUT: u32 = 1460;

/// A launched helper.
pub struct Process {
    pub pid: u32,
    pub(super) handle: Handle,
}

/// Starts the helper with these arguments: the process, or the Windows error code. Tests give their own.
pub type Launcher = Box<dyn FnOnce(&str) -> Result<Process, u32> + Send>;

/// Through the UAC prompt. Blocks while the prompt is up (this runs on the connection's thread).
pub fn elevated(owner: isize) -> Launcher {
    Box::new(move |arguments| {
        let exe = std::env::current_exe().map_err(|_| ERROR_FILE_NOT_FOUND)?;
        let file: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(exe.as_os_str()).chain([0]).collect();
        let arguments = pipe::wide(arguments);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let mut info = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
                hwnd: HWND(owner as *mut _),
                lpVerb: w!("runas"),
                lpFile: PCWSTR(file.as_ptr()),
                lpParameters: PCWSTR(arguments.as_ptr()),
                nShow: SW_HIDE.0,
                ..Default::default()
            };
            // Declining the prompt fails with ERROR_CANCELLED.
            ShellExecuteExW(&mut info).map_err(|e| pipe::code(&e))?;
            if info.hProcess.is_invalid() {
                return Err(ERROR_FILE_NOT_FOUND);
            }
            let handle = Handle(info.hProcess);
            Ok(Process { pid: GetProcessId(handle.0), handle })
        }
    })
}

/// The helper without elevation (test runs: it cannot open a volume, which is the failure path).
pub fn unelevated(mut command: std::process::Command) -> Launcher {
    Box::new(move |arguments| {
        let child = command.args(arguments.split(' ')).spawn().map_err(|e| e.raw_os_error().unwrap_or(0) as u32)?;
        let pid = child.id();
        // The handle is opened again so that `Process` owns one like any other.
        let handle = pipe::open_process(pid)?;
        Ok(Process { pid, handle })
    })
}

#[derive(Debug)]
pub enum Event {
    LaunchFailed(u32),
    /// The helper is running and connected (the prompt was approved).
    Connected,
    Message(Response),
    /// The connection ended.
    Gone,
}

/// A running (or starting) helper. Dropping it tells the helper to exit.
pub struct Client(Sender<Request>);

impl Client {
    pub fn start(launch: Launcher, on_event: impl Fn(Event) + Send + Sync + 'static) -> Client {
        let (tx, rx) = channel::<Request>();
        let on_event = Arc::new(on_event);
        let report = on_event.clone();
        let spawned = std::thread::Builder::new().name("pebl-drive".into()).spawn(move || {
            let pipe = match connect(launch) {
                Ok(pipe) => Arc::new(pipe),
                Err(code) => return report(Event::LaunchFailed(code)),
            };
            if !pipe.write_all(&Request::Hello(proto::VERSION).encode()) {
                return report(Event::Gone);
            }
            report(Event::Connected);
            let (reading, events) = (pipe.clone(), report.clone());
            let reader = std::thread::Builder::new().name("pebl-drive-read".into()).spawn(move || {
                while let Some(response) = reading.read_frame(proto::MAX_TO_APP).and_then(|(kind, payload)| Response::decode(kind, &payload)) {
                    events(Event::Message(response));
                }
                events(Event::Gone);
            });
            if reader.is_err() {
                return report(Event::Gone);
            }
            while let Ok(request) = rx.recv() {
                if !pipe.write_all(&request.encode()) {
                    return;
                }
            }
            // Dropped: the helper exits, which ends the reader.
            pipe.write_all(&Request::Quit.encode());
        });
        if spawned.is_err() {
            on_event(Event::LaunchFailed(ERROR_ACCESS_DENIED));
        }
        Client(tx)
    }

    /// Queued; never blocks.
    pub fn send(&self, request: Request) {
        let _ = self.0.send(request);
    }
}

fn connect(launch: Launcher) -> Result<Pipe, u32> {
    // Random per session (a version 4 GUID).
    let id = unsafe { CoCreateGuid() }.map_err(|e| pipe::code(&e))?;
    let id = format!("{:032x}", id.to_u128());
    let name = super::helper::pipe_name(&id).ok_or(ERROR_ACCESS_DENIED)?;
    let process = launch(&format!("--index-helper {id} {}", std::process::id()))?;
    let begun = Instant::now();
    // The helper needs a moment to make the pipe.
    loop {
        match Pipe::client(&name) {
            Ok(pipe) => {
                // The other end must be the process that was just launched.
                return if pipe.server_process() == Some(process.pid) { Ok(pipe) } else { Err(ERROR_ACCESS_DENIED) };
            }
            Err(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY) if begun.elapsed() < CONNECT => {
                if pipe::signalled(&process.handle, 50) {
                    return Err(exit_code(&process));
                }
            }
            Err(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY) => return Err(ERROR_TIMEOUT),
            Err(e) => return Err(e),
        }
    }
}

/// Why a helper that already exited did (it returns a Windows error code).
fn exit_code(process: &Process) -> u32 {
    let mut code = 0;
    unsafe {
        let _ = windows::Win32::System::Threading::GetExitCodeProcess(process.handle.0, &mut code);
    }
    if code == 0 { ERROR_FILE_NOT_FOUND } else { code }
}
