//! The app's one handle on file search: the engine on user folders, the Full Drive helper, and the rules between them
//! (`search::mode`). Lives on the UI thread; nothing here blocks.

use super::{
    client::{self, Client},
    engine::{self, Engine},
    roots,
};
use crate::search::{
    Row, Status,
    mode::{Input, Machine, Mode, Step},
    proto::{Found, Request, Response},
};
use std::{ffi::OsString, io::Write, os::windows::ffi::OsStringExt, sync::Arc, time::Instant};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

pub enum Event {
    Local(engine::Reply),
    /// From helper connection number .0.
    Drive(u32, client::Event),
}

/// The user's settings the hub works from.
#[derive(Clone, Default)]
pub struct Settings {
    pub folders: Vec<String>,
    pub excluded: Vec<String>,
    /// Full Drive is the saved choice.
    pub drive: bool,
}

/// What changed for the app.
#[derive(Default)]
pub struct Update {
    pub results: Option<(u64, Vec<Row>)>,
    pub status: bool,
    pub mode: bool,
    /// Save this choice (true: Full Drive).
    pub save_drive: Option<bool>,
}

type Post = Arc<dyn Fn(Event) + Send + Sync>;

pub struct Hub {
    engine: Option<Engine>,
    helper: Option<(u32, Client)>,
    serial: u32,
    machine: Machine,
    settings: Settings,
    owner: isize,
    send: Post,
    open: bool,
    generation: u64,
    text: String,
    /// Each source's latest results: (query number, rows).
    local: (u64, Vec<Row>),
    drive: (u64, Vec<Row>),
    local_status: Status,
    drive_status: Status,
    /// `PEBL_SEARCH_STATS`: counts and times (never names) appended here, for measuring Full Drive by hand.
    stats: Option<std::fs::File>,
    asked: Instant,
    launched: Instant,
}

/// Unattended runs set these; they must never bring up the UAC prompt.
fn test_run() -> bool {
    std::env::var_os("PEBL_TRACE").is_some() || std::env::var_os("PEBL_SEARCH_ROOTS").is_some()
}

fn launcher(owner: isize) -> client::Launcher {
    if !test_run() {
        return client::elevated(owner);
    }
    match (std::env::var("PEBL_SEARCH_ELEVATE").as_deref(), std::env::current_exe()) {
        // The real helper without rights: it fails to open a volume.
        (Ok("direct"), Ok(exe)) => client::unelevated(std::process::Command::new(exe)),
        // As if the prompt were declined.
        _ => Box::new(|_| Err(crate::search::mode::ERROR_CANCELLED)),
    }
}

/// The window the prompt belongs to: ours in front (the one just clicked, often Settings), else the island.
fn own_foreground(island: isize) -> isize {
    let window = unsafe { GetForegroundWindow() };
    let mut process = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
    if process == std::process::id() { window.0 as isize } else { island }
}

fn row(found: Found) -> Row {
    Row { score: found.score, name: found.name, parent: found.parent, path: OsString::from_wide(&found.path).into(), dir: found.dir }
}

impl Hub {
    pub fn new(settings: Settings, owner: isize, send: impl Fn(Event) + Send + Sync + 'static) -> Hub {
        let send: Post = Arc::new(send);
        let mut machine = Machine::default();
        machine.on(Input::Startup { drive: settings.drive });
        let local = send.clone();
        let engine = Engine::start(Self::config(&settings, false), move |reply| local(Event::Local(reply)));
        let stats = std::env::var_os("PEBL_SEARCH_STATS").and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
        Hub {
            engine,
            helper: None,
            serial: 0,
            machine,
            settings,
            owner,
            send,
            open: false,
            generation: 0,
            text: String::new(),
            local: Default::default(),
            drive: Default::default(),
            local_status: Status::default(),
            drive_status: Status::default(),
            stats,
            asked: Instant::now(),
            launched: Instant::now(),
        }
    }

    /// The app's own engine: user folders, or (beside the helper) the fixed drives it leaves out because they are not NTFS.
    fn config(settings: &Settings, beside_helper: bool) -> engine::Config {
        let walk_delay = std::env::var("PEBL_SEARCH_DELAY_MS").ok().filter(|_| test_run()).and_then(|ms| ms.parse().ok()).map(std::time::Duration::from_millis);
        let drives = beside_helper.then(|| if test_run() { Vec::new() } else { roots::fixed_drives().1 });
        engine::Config { folders: settings.folders.clone(), excluded: settings.excluded.clone(), drives, walk_delay, rearm_delay: None }
    }

    pub fn mode(&self) -> Mode {
        self.machine.mode
    }

    pub fn notice(&self) -> Option<String> {
        self.machine.notice.map(|n| n.text())
    }

    /// Both sources together in Full Drive, the app's own otherwise.
    pub fn status(&self) -> Status {
        let (a, b) = (self.local_status, self.drive_status);
        if self.machine.mode != Mode::Drive {
            return a;
        }
        Status {
            files: a.files + b.files,
            bytes: a.bytes + b.bytes,
            indexing: a.indexing || b.indexing,
            scanned: a.scanned + b.scanned,
            offline: a.offline + b.offline,
            frozen: a.frozen + b.frozen,
        }
    }

    pub fn query(&mut self, text: String) -> u64 {
        self.generation += 1;
        self.text = text;
        self.asked = Instant::now();
        self.ask();
        self.generation
    }

    fn ask(&self) {
        if let Some(engine) = &self.engine {
            engine.query(self.generation, self.text.clone());
        }
        if self.machine.mode == Mode::Drive
            && let Some((_, helper)) = &self.helper
        {
            helper.send(Request::Query(self.generation, self.text.clone()));
        }
    }

    pub fn set_open(&mut self, open: bool) {
        self.open = open;
        if !open {
            self.text.clear();
            self.local = Default::default();
            self.drive = Default::default();
        }
        if let Some(engine) = &self.engine {
            engine.set_open(open);
        }
        if let Some((_, helper)) = &self.helper {
            helper.send(Request::Open(open));
        }
    }

    pub fn configure(&mut self, folders: Vec<String>, excluded: Vec<String>) {
        self.settings.folders = folders;
        self.settings.excluded = excluded;
        if let Some(engine) = &self.engine {
            engine.configure(Self::config(&self.settings, self.machine.mode == Mode::Drive));
        }
    }

    pub fn rebuild(&self) {
        if let Some(engine) = &self.engine {
            engine.rebuild();
        }
        if let Some((_, helper)) = &self.helper {
            helper.send(Request::Rebuild);
        }
    }

    /// Asks the engine for a fresh status.
    pub fn report(&self) {
        if let Some(engine) = &self.engine {
            engine.report();
        }
    }

    /// The user's choice of scope.
    pub fn set_drive(&mut self, drive: bool) -> Update {
        self.step(if drive { Input::Enable } else { Input::Disable })
    }

    fn step(&mut self, input: Input) -> Update {
        let step = self.machine.on(input);
        self.act(step)
    }

    fn act(&mut self, step: Step) -> Update {
        let mut update = Update { mode: true, status: true, save_drive: step.save, results: None };
        if let Some(drive) = step.save {
            self.settings.drive = drive;
        }
        if step.stop_helper || step.launch {
            self.helper = None;
            self.drive = Default::default();
            self.drive_status = Status::default();
        }
        if step.launch {
            self.serial += 1;
            self.launched = Instant::now();
            let (send, serial) = (self.send.clone(), self.serial);
            let helper = Client::start(launcher(own_foreground(self.owner)), move |event| send(Event::Drive(serial, event)));
            helper.send(Request::Open(self.open));
            self.helper = Some((serial, helper));
        }
        if let Some(beside_helper) = step.local {
            // The user-folder index is only given up once the helper is ready, and comes back if it goes.
            self.local = Default::default();
            if let Some(engine) = &self.engine {
                engine.configure(Self::config(&self.settings, beside_helper));
            }
            if self.open {
                self.ask();
            }
        }
        // Without a helper the engine's last answer is the answer.
        if self.machine.mode != Mode::Drive && self.local.0 == self.generation && self.open {
            update.results = Some((self.generation, self.local.1.clone()));
        }
        update
    }

    /// The merged results of the current query, once whoever must answer has.
    fn merged(&self) -> Option<(u64, Vec<Row>)> {
        if self.machine.mode != Mode::Drive {
            return (self.local.0 == self.generation).then(|| (self.generation, self.local.1.clone()));
        }
        if self.drive.0 != self.generation {
            return None;
        }
        let mut rows = self.drive.1.clone();
        if self.local.0 == self.generation {
            rows.extend(self.local.1.iter().cloned());
            rows.sort_by_key(|r| (std::cmp::Reverse(r.score), r.name.len()));
            rows.truncate(crate::search::TOP);
        }
        Some((self.generation, rows))
    }

    fn log(&mut self, line: std::fmt::Arguments) {
        if let Some(file) = &mut self.stats {
            let _ = writeln!(file, "{line}");
        }
    }

    pub fn on(&mut self, event: Event) -> Update {
        match event {
            Event::Local(engine::Reply::Results { generation, rows }) => {
                self.local = (generation, rows);
                Update { results: self.merged().filter(|_| generation == self.generation), ..Update::default() }
            }
            Event::Local(engine::Reply::Status(status)) => {
                self.local_status = status;
                Update { status: true, ..Update::default() }
            }
            Event::Drive(serial, _) if self.helper.as_ref().is_none_or(|h| h.0 != serial) => Update::default(),
            Event::Drive(_, client::Event::Connected) => {
                // Timed from here: the time spent at the prompt is the user's.
                self.launched = Instant::now();
                Update::default()
            }
            Event::Drive(_, client::Event::Message(Response::Results(generation, found))) => {
                self.drive = (generation, found.into_iter().map(row).collect());
                let (ms, mode) = (self.asked.elapsed().as_secs_f64() * 1000.0, self.machine.mode);
                if generation == self.generation && !self.text.is_empty() {
                    self.log(format_args!("query_ms={ms:.2} mode={mode:?}"));
                }
                Update { results: self.merged(), ..Update::default() }
            }
            Event::Drive(_, client::Event::Message(Response::Status(status))) => {
                self.drive_status = status;
                if !status.indexing {
                    self.log(format_args!("helper entries={} index_bytes={} drives_offline={} drives_without_updates={}", status.files, status.bytes, status.offline, status.frozen));
                }
                Update { status: true, ..Update::default() }
            }
            Event::Drive(_, client::Event::Message(Response::Ready)) => {
                let ms = self.launched.elapsed().as_millis();
                self.log(format_args!("ready_ms={ms}"));
                self.step(Input::Ready)
            }
            Event::Drive(_, client::Event::Message(Response::Failed(code))) => self.step(Input::Failed(code)),
            Event::Drive(_, client::Event::LaunchFailed(code)) => self.step(Input::LaunchFailed(code)),
            Event::Drive(_, client::Event::Gone) => self.step(Input::Gone),
        }
    }
}
