//! `pebl.exe --index-helper <random id> <app process id>`: the elevated process behind Full Drive. It indexes the
//! NTFS volumes in memory, follows their change journals, and answers queries from the one app that launched it. It
//! opens, runs, moves, writes and deletes nothing. It exits when told to, when the pipe breaks or when the app exits.

use super::{
    pipe::{self, Handle, Pipe},
    roots,
    volume::{self, Journal},
};
use crate::search::{
    Status,
    drive::{Builder, Filter, Volume},
    index::{APP, DIR},
    proto::{self, Found, Request, Response},
    rank::{self, Match, Searcher},
    usn::{self, Fault},
};
use std::{
    ffi::{OsStr, OsString},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel},
    },
    time::{Duration, Instant},
};
use windows::Win32::System::{
    LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories},
    Threading::{GetCurrentThread, INFINITE, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN},
};

const PROGRESS: Duration = Duration::from_millis(250);
/// A shown list is searched again for file changes at most this often (a system drive changes constantly).
const AGAIN: Duration = Duration::from_millis(500);
/// A volume is indexed again once nothing has asked for it for this long.
const REBUILD_AFTER: Duration = Duration::from_secs(2);
/// Journal faults in a row before a volume is left without live updates.
const GIVE_UP: u32 = 3;
const CONNECT_MS: u32 = 60_000;
const ERROR_ACCESS_DENIED: u32 = 5;

/// What the helper indexes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    Volumes,
    /// A made-up volume of this many files (measurements and tests: nothing real is read).
    Synthetic(usize),
}

pub fn pipe_name(id: &str) -> Option<String> {
    (!id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')).then(|| format!(r"\\.\pipe\pebl-search-{id}"))
}

/// The process entry point; returns its exit code (0, or a Windows error).
pub fn main(args: impl Iterator<Item = String>) -> i32 {
    // Nothing is loaded from the program's own folder while elevated.
    unsafe {
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
    }
    let args: Vec<String> = args.collect();
    let (Some(name), Some(parent)) = (args.first().and_then(|id| pipe_name(id)), args.get(1).and_then(|p| p.parse().ok())) else { return 87 };
    // The made-up volume exists for test runs only.
    let synthetic = std::env::var("PEBL_SEARCH_SYNTHETIC").ok().and_then(|n| n.parse().ok());
    let source = synthetic.map_or(Source::Volumes, Source::Synthetic);
    serve(&name, parent, source).err().map_or(0, |e| e as i32)
}

enum Message {
    Request(Request),
    Built { volume: usize, result: Result<(Volume, Option<Journal>), u32> },
    Changes { volume: usize, epoch: u64, result: Result<Vec<u8>, u32> },
    Quit,
}

struct Slot {
    letter: char,
    index: Option<Volume>,
    searcher: Searcher,
    /// Counts builds: changes from an earlier journal reader are ignored, and it ends.
    epoch: Arc<AtomicU64>,
    building: bool,
    rebuild_at: Option<Instant>,
    faults: u32,
    frozen: bool,
    offline: bool,
}

struct Helper {
    pipe: Arc<Pipe>,
    tx: SyncSender<Message>,
    latest: Arc<AtomicU64>,
    source: Source,
    filter: Box<dyn Fn(char) -> Filter + Send>,
    profile: Option<PathBuf>,
    slots: Vec<Slot>,
    seen: Arc<AtomicUsize>,
    ready: bool,
    open: bool,
    query: Option<(u64, String)>,
    /// The volume versions the last results came from, when, and what was sent.
    answered: u64,
    searched: Instant,
    sent: (u64, Vec<Found>),
    reported: Instant,
}

/// What is left out of `letter`'s volume, and where its apps are, for the user whose profile is `profile`.
fn filter_for(letter: char, profile: Option<&Path>) -> Filter {
    let on_volume = |p: &Path| {
        let text = p.to_string_lossy();
        let rest = text.strip_prefix(&format!("{letter}:\\")).or_else(|| text.strip_prefix(&format!("{}:\\", letter.to_ascii_lowercase())))?;
        Some(PathBuf::from(rest))
    };
    let mine = profile.and_then(on_volume);
    let mut excluded = Vec::new();
    let mut apps = Vec::new();
    if let Some(mine) = &mine {
        excluded.push(mine.join(r"AppData\Local\Temp"));
        apps.push(mine.join(r"AppData\Roaming\Microsoft\Windows\Start Menu"));
    }
    apps.push(PathBuf::from(r"ProgramData\Microsoft\Windows\Start Menu"));
    Filter { profile: profile.and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()), excluded, apps }
}

/// Serves the app process `parent` on pipe `name` until it is done.
pub fn serve(name: &str, parent: u32, source: Source) -> Result<(), u32> {
    let process = pipe::open_process(parent)?;
    // Only another copy of this program may ask.
    if !pipe::image_path(&process).is_some_and(|p| pipe::same_program(&p)) {
        return Err(ERROR_ACCESS_DENIED);
    }
    let (token, sid) = pipe::user(&process)?;
    // The asking user's profile (not the helper's: another account may have approved the prompt).
    let profile = roots::profile_of(&token);
    let pipe = Pipe::server(name, &sid)?;
    if !pipe.accept(parent, &process, CONNECT_MS) {
        return Err(ERROR_ACCESS_DENIED);
    }
    let pipe = Arc::new(pipe);
    let (tx, rx) = sync_channel(16);
    let latest = Arc::new(AtomicU64::new(0));
    listen(pipe.clone(), tx.clone(), latest.clone());
    watch_parent(process, tx.clone());
    let letters = match source {
        Source::Volumes => roots::fixed_drives().0,
        Source::Synthetic(_) => vec!['C'],
    };
    let mine = profile.clone();
    let mut helper = Helper {
        pipe,
        tx,
        latest,
        source,
        filter: Box::new(move |letter| filter_for(letter, mine.as_deref())),
        profile,
        slots: letters.into_iter().map(|letter| Slot { letter, index: None, searcher: Searcher::default(), epoch: Arc::default(), building: false, rebuild_at: None, faults: 0, frozen: false, offline: false }).collect(),
        seen: Arc::new(AtomicUsize::new(0)),
        ready: false,
        open: false,
        query: None,
        answered: 0,
        searched: Instant::now(),
        sent: Default::default(),
        reported: Instant::now(),
    };
    helper.run(&rx)
}

fn listen(pipe: Arc<Pipe>, tx: SyncSender<Message>, latest: Arc<AtomicU64>) {
    let _ = std::thread::Builder::new().name("pebl-helper-read".into()).spawn(move || {
        let mut greeted = false;
        while let Some(request) = pipe.read_frame(proto::MAX_TO_HELPER).and_then(|(kind, payload)| Request::decode(kind, &payload)) {
            match &request {
                Request::Hello(proto::VERSION) => greeted = true,
                Request::Hello(_) | Request::Quit => break,
                _ if !greeted => break,
                // A newer query stops the one being answered.
                Request::Query(generation, _) => latest.store(*generation, Relaxed),
                _ => {}
            }
            if tx.send(Message::Request(request)).is_err() {
                return;
            }
        }
        let _ = tx.send(Message::Quit);
    });
}

fn watch_parent(parent: Handle, tx: SyncSender<Message>) {
    let _ = std::thread::Builder::new().name("pebl-helper-parent".into()).spawn(move || {
        pipe::signalled(&parent, INFINITE);
        let _ = tx.send(Message::Quit);
    });
}

fn build_volume(letter: char, filter: Filter, seen: &AtomicUsize) -> Result<(Volume, Option<Journal>), u32> {
    let handle = volume::open(letter)?;
    // Noted first, so changes made while listing are replayed.
    let journal = match volume::journal(&handle) {
        Ok(journal) => Some(journal),
        Err(e) if usn::classify(e) == Fault::NoJournal => None,
        Err(e) => return Err(e),
    };
    let mut builder = Builder::default();
    let mut name = Vec::new();
    volume::enumerate(
        &handle,
        |record| {
            name.clear();
            name.extend(record.name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])));
            builder.push(record.id, record.parent, record.attributes, &OsString::from_wide(&name));
            seen.fetch_add(1, Relaxed);
        },
        || false,
    )?;
    Ok((builder.finish(PathBuf::from(format!("{letter}:\\")), filter), journal))
}

/// A made-up volume with `files` files, built the way a real one is.
fn synthetic(files: usize, filter: Filter, seen: &AtomicUsize) -> Volume {
    const WORDS: [&str; 20] = ["report", "invoice", "photo", "draft", "budget", "meeting", "notes", "final", "backup", "config", "setup", "readme", "project", "summary", "design", "screen", "video", "music", "archive", "index"];
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = move |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    let mut builder = Builder::default();
    let folders = files / 14 + 1;
    for d in 0..folders {
        let parent = if d < 20 { usn::ROOT_RECORD } else { 100 + random(d) as u64 };
        builder.push(100 + d as u64, parent, 0x10, OsStr::new(&format!("{}-{d}", WORDS[random(20)])));
    }
    for f in 0..files {
        let name = format!("{}_{}_{f}.{}", WORDS[random(20)], WORDS[random(20)], ["pdf", "docx", "jpg", "png", "txt", "rs", "json", "mp4"][random(8)]);
        builder.push((100 + folders + f) as u64, 100 + random(folders) as u64, 0x20, OsStr::new(&name));
        seen.fetch_add(1, Relaxed);
    }
    builder.finish(PathBuf::from("C:\\"), filter)
}

impl Helper {
    fn send(&self, response: Response) -> bool {
        self.pipe.write_all(&response.encode())
    }

    fn start_build(&mut self, volume: usize) {
        let source = self.source;
        let slot = &mut self.slots[volume];
        if slot.building {
            return;
        }
        slot.building = true;
        slot.rebuild_at = None;
        let (letter, filter, tx, seen) = (slot.letter, (self.filter)(slot.letter), self.tx.clone(), self.seen.clone());
        let spawned = std::thread::Builder::new().name("pebl-helper-index".into()).spawn(move || {
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
            }
            crate::eco_thread();
            let result = match source {
                Source::Volumes => build_volume(letter, filter, &seen),
                Source::Synthetic(files) => Ok((synthetic(files, filter, &seen), None)),
            };
            let _ = tx.send(Message::Built { volume, result });
        });
        slot.building = spawned.is_ok();
    }

    /// Reads a volume's journal on its own thread, which blocks until there is something.
    fn follow(&self, volume: usize, mut journal: Journal) {
        let (letter, current, tx) = (self.slots[volume].letter, self.slots[volume].epoch.clone(), self.tx.clone());
        let epoch = current.load(Relaxed);
        let _ = std::thread::Builder::new().name("pebl-helper-journal".into()).spawn(move || {
            crate::eco_thread();
            let handle = match volume::open(letter) {
                Ok(h) => h,
                Err(e) => {
                    let _ = tx.send(Message::Changes { volume, epoch, result: Err(e) });
                    return;
                }
            };
            let mut buffer = Vec::new();
            loop {
                let result = volume::read(&handle, journal, &mut buffer).and_then(|n| {
                    let data = volume::as_bytes(&buffer, n).to_vec();
                    journal.next = data.get(..8).and_then(|c| c.try_into().ok()).map(i64::from_le_bytes).ok_or(13u32)?;
                    Ok(data)
                });
                let failed = result.is_err();
                // Replaced by a rebuild while it waited.
                if current.load(Relaxed) != epoch {
                    return;
                }
                if tx.send(Message::Changes { volume, epoch, result }).is_err() || failed {
                    return;
                }
            }
        });
    }

    fn status(&self) -> Status {
        Status {
            files: self.slots.iter().filter_map(|s| s.index.as_ref()).map(|v| v.index.files()).sum(),
            bytes: self.slots.iter().filter_map(|s| s.index.as_ref()).map(Volume::bytes).sum(),
            indexing: !self.ready,
            scanned: self.seen.load(Relaxed),
            offline: self.slots.iter().filter(|s| s.offline).count(),
            frozen: self.slots.iter().filter(|s| s.frozen).count(),
        }
    }

    fn report(&mut self) -> bool {
        self.reported = Instant::now();
        let status = self.status();
        self.send(Response::Status(status))
    }

    fn versions(&self) -> u64 {
        self.slots.iter().filter_map(|s| s.index.as_ref().map(|v| v.index.version + (s.epoch.load(Relaxed) << 40))).sum()
    }

    fn row(&self, volume: &Volume, found: Match) -> Option<Found> {
        let path = volume.index.path(found.id)?;
        let mut name = path.file_name()?.to_string_lossy().into_owned();
        if volume.index.flags(found.id) & APP != 0 && rank::is_shortcut(name.as_bytes()) {
            name.truncate(name.len() - 4);
        }
        let parent = path.parent()?;
        let shown = self.profile.as_deref().and_then(|h| parent.strip_prefix(h).ok()).filter(|p| !p.as_os_str().is_empty()).unwrap_or(parent);
        Some(Found { score: found.score, dir: volume.index.flags(found.id) & DIR != 0, name, parent: shown.to_string_lossy().into_owned(), path: path.as_os_str().encode_wide().collect() })
    }

    /// Answers the current query from every volume. `false` if the app is gone.
    fn search(&mut self) -> bool {
        let Some((generation, text)) = self.query.clone() else { return true };
        let latest = self.latest.clone();
        let mut best: Vec<(Match, usize)> = Vec::new();
        for (k, slot) in self.slots.iter_mut().enumerate() {
            let Some(volume) = &slot.index else { continue };
            let Some(found) = slot.searcher.search(&volume.index, &text, || latest.load(Relaxed) != generation) else { return true };
            best.extend(found.into_iter().map(|m| (m, k)));
        }
        best.sort_by_key(|(m, k)| (m.order(), *k));
        best.truncate(crate::search::TOP);
        let rows: Vec<Found> = best.into_iter().filter_map(|(m, k)| self.row(self.slots[k].index.as_ref()?, m)).collect();
        self.answered = self.versions();
        self.searched = Instant::now();
        // Nothing the app has not got already.
        if self.sent.0 == generation && self.sent.1 == rows {
            return true;
        }
        self.sent = (generation, rows.clone());
        self.send(Response::Results(generation, rows))
    }

    fn built(&mut self, volume: usize, result: Result<(Volume, Option<Journal>), u32>) -> Result<(), u32> {
        let slot = &mut self.slots[volume];
        slot.building = false;
        match result {
            Ok((index, journal)) => {
                slot.epoch.fetch_add(1, Relaxed);
                slot.offline = false;
                slot.index = Some(index);
                slot.searcher.forget();
                slot.frozen = journal.is_none() || slot.faults >= GIVE_UP;
                if let Some(journal) = journal.filter(|_| !slot.frozen) {
                    self.follow(volume, journal);
                }
            }
            Err(e) => {
                slot.offline = true;
                slot.index = None;
                // Not one volume can be read at all (no rights): say why and stop.
                if !self.ready && self.slots.iter().all(|s| s.offline) {
                    return Err(e);
                }
            }
        }
        if !self.ready && self.slots.iter().all(|s| s.index.is_some() || s.offline) {
            self.ready = true;
            self.send(Response::Ready);
        }
        self.report();
        Ok(())
    }

    fn changes(&mut self, volume: usize, epoch: u64, result: Result<Vec<u8>, u32>) {
        let slot = &mut self.slots[volume];
        if slot.epoch.load(Relaxed) != epoch {
            return;
        }
        let Some(index) = &mut slot.index else { return };
        let fault = match result {
            Ok(buffer) => match usn::records(&buffer) {
                Some((_, records)) => {
                    slot.faults = 0;
                    let mut again = false;
                    let mut name = Vec::new();
                    for record in &records {
                        name.clear();
                        name.extend(record.name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])));
                        again |= index.change(record, &OsString::from_wide(&name));
                    }
                    index.settle();
                    if again {
                        slot.rebuild_at = Some(Instant::now() + REBUILD_AFTER);
                    }
                    return;
                }
                None => Fault::Rebuild,
            },
            Err(e) => usn::classify(e),
        };
        // This reader has ended.
        slot.epoch.fetch_add(1, Relaxed);
        match fault {
            // A rebuild finds the journal missing too and indexes once.
            Fault::Rebuild | Fault::NoJournal => {
                slot.faults += 1;
                slot.rebuild_at = Some(Instant::now() + REBUILD_AFTER * slot.faults.min(GIVE_UP));
            }
            Fault::Gone => {
                slot.index = None;
                slot.offline = true;
            }
        }
        self.report();
    }

    fn run(&mut self, rx: &Receiver<Message>) -> Result<(), u32> {
        for volume in 0..self.slots.len() {
            self.start_build(volume);
        }
        if self.slots.is_empty() {
            self.ready = true;
            self.send(Response::Ready);
        }
        loop {
            let now = Instant::now();
            for volume in 0..self.slots.len() {
                if self.slots[volume].rebuild_at.is_some_and(|at| at <= now) {
                    self.start_build(volume);
                }
            }
            if self.open && !self.ready && self.reported.elapsed() >= PROGRESS && !self.report() {
                return Ok(());
            }
            // Search again if the files changed under a shown list.
            let stale = self.open && self.query.is_some() && self.answered != self.versions();
            if stale && self.searched.elapsed() >= AGAIN && !self.search() {
                return Ok(());
            }
            // Forever, unless progress is shown, or a rebuild or another search is waiting.
            let progress = (self.open && !self.ready).then(|| self.reported + PROGRESS);
            let again = (stale && self.answered != self.versions()).then(|| self.searched + AGAIN);
            let wake = self.slots.iter().filter(|s| !s.building).filter_map(|s| s.rebuild_at).chain(progress).chain(again).min();
            let message = match wake {
                Some(at) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            let message = match message {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            };
            let alive = match message {
                Message::Quit => return Ok(()),
                Message::Request(Request::Query(generation, text)) => {
                    if generation == self.latest.load(Relaxed) {
                        self.query = Some((generation, text));
                        self.search()
                    } else {
                        true
                    }
                }
                Message::Request(Request::Open(open)) => {
                    self.open = open;
                    if !open {
                        self.query = None;
                        self.slots.iter_mut().for_each(|s| s.searcher.forget());
                    }
                    !open || self.report()
                }
                Message::Request(Request::Rebuild) => {
                    for volume in 0..self.slots.len() {
                        self.slots[volume].faults = 0;
                        self.start_build(volume);
                    }
                    true
                }
                Message::Request(Request::Hello(_) | Request::Quit) => true,
                Message::Built { volume, result } => {
                    if let Err(e) = self.built(volume, result) {
                        self.send(Response::Failed(e));
                        return Err(e);
                    }
                    true
                }
                Message::Changes { volume, epoch, result } => {
                    self.changes(volume, epoch, result);
                    true
                }
            };
            if !alive {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! The real helper and the real pipe, unelevated. Other processes are copies of this test program.
    use super::*;
    use crate::search::win::client::{Client, Event, Launcher, Process};
    use std::{
        process::{Child, Command, Stdio},
        sync::mpsc::{Receiver, channel},
        thread::JoinHandle,
    };
    use windows::{
        Win32::{
            Foundation::{HLOCAL, LocalFree},
            Security::{
                Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT},
                DACL_SECURITY_INFORMATION, LABEL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
            },
            Storage::FileSystem::PIPE_ACCESS_DUPLEX,
            System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE},
            UI::Shell::IsUserAnAdmin,
        },
        core::{PCWSTR, PWSTR},
    };

    /// A made-up session id.
    fn id(tag: &str) -> (String, String) {
        let id = format!("{:x}-{tag}", std::process::id());
        let name = pipe_name(&id).unwrap();
        (id, name)
    }

    /// Runs one of the ignored `child_*` tests below as another process.
    fn child(test: &str, env: &[(&str, String)]) -> Child {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args([&format!("search::win::helper::tests::{test}"), "--exact", "--ignored", "--quiet"]).stdout(Stdio::null()).stderr(Stdio::null());
        for (k, v) in env {
            command.env(k, v);
        }
        command.spawn().unwrap()
    }

    #[test]
    #[ignore = "a child process of other tests"]
    fn child_sleeps() {
        if std::env::var_os("PEBL_CHILD").is_some() {
            std::thread::sleep(Duration::from_secs(30));
        }
    }

    #[test]
    #[ignore = "a child process of other tests"]
    fn child_client() {
        let Ok(name) = std::env::var("PEBL_CHILD_PIPE") else { return };
        let pipe = connect(&name).expect("connect");
        assert!(pipe.write_all(&Request::Hello(proto::VERSION).encode()));
        while pipe.read_frame(proto::MAX_TO_APP).is_some() {}
    }

    #[test]
    #[ignore = "a child process of other tests"]
    fn child_helper() {
        let (Ok(name), Ok(parent)) = (std::env::var("PEBL_CHILD_PIPE"), std::env::var("PEBL_CHILD_PARENT")) else { return };
        let source = std::env::var("PEBL_CHILD_SYNTHETIC").ok().and_then(|n| n.parse().ok()).map_or(Source::Volumes, Source::Synthetic);
        std::process::exit(serve(&name, parent.parse().unwrap(), source).err().map_or(0, |e| e as i32));
    }

    fn connect(name: &str) -> Result<Pipe, u32> {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            match Pipe::client(name) {
                Err(2 | 231) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
                other => return other,
            }
        }
    }

    fn serving(name: &str, parent: u32, source: Source) -> JoinHandle<Result<(), u32>> {
        let name = name.to_owned();
        std::thread::spawn(move || serve(&name, parent, source))
    }

    fn finish(helper: JoinHandle<Result<(), u32>>) -> Result<(), u32> {
        let end = Instant::now() + Duration::from_secs(20);
        while !helper.is_finished() {
            assert!(Instant::now() < end, "the helper did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
        helper.join().unwrap()
    }

    fn until(events: &Receiver<Event>, mut wanted: impl FnMut(&Event) -> bool) -> Event {
        loop {
            let event = events.recv_timeout(Duration::from_secs(120)).expect("an event in time");
            if wanted(&event) {
                return event;
            }
        }
    }

    /// A client whose "helper" is a thread of this process.
    fn in_process(files: usize) -> (Client, Receiver<Event>, std::sync::Arc<std::sync::Mutex<Option<JoinHandle<Result<(), u32>>>>>) {
        let helper = std::sync::Arc::new(std::sync::Mutex::new(None));
        let started = helper.clone();
        let me = std::process::id();
        let launch: Launcher = Box::new(move |arguments| {
            let id = arguments.split(' ').nth(1).unwrap();
            *started.lock().unwrap() = Some(serving(&pipe_name(id).unwrap(), me, Source::Synthetic(files)));
            Ok(Process { pid: me, handle: pipe::open_process(me)? })
        });
        let (tx, rx) = channel();
        let tx = std::sync::Mutex::new(tx);
        (Client::start(launch, move |e| drop(tx.lock().unwrap().send(e))), rx, helper)
    }

    #[test]
    fn answers_queries_and_exits_when_dropped() {
        let (client, events, helper) = in_process(3000);
        until(&events, |e| matches!(e, Event::Message(Response::Ready)));
        client.send(Request::Open(true));
        client.send(Request::Query(1, "report".into()));
        let Event::Message(Response::Results(1, rows)) = until(&events, |e| matches!(e, Event::Message(Response::Results(..)))) else { panic!() };
        assert_eq!(rows.len(), crate::search::TOP);
        assert!(rows[0].name.contains("report") && rows[0].path.starts_with(&[67, 58, 92]), "{rows:?}");
        client.send(Request::Rebuild);
        until(&events, |e| matches!(e, Event::Message(Response::Status(s)) if s.files > 3000));
        drop(client);
        let helper = helper.lock().unwrap().take().unwrap();
        assert_eq!(finish(helper), Ok(()));
        until(&events, |e| matches!(e, Event::Gone));
    }

    #[test]
    fn a_malformed_message_ends_it() {
        let (_, name) = id("a1");
        let helper = serving(&name, std::process::id(), Source::Synthetic(10));
        let pipe = connect(&name).unwrap();
        assert!(pipe.write_all(&Request::Hello(proto::VERSION).encode()));
        assert!(pipe.write_all(&[9, 0, 0, 0, 0]));
        assert_eq!(finish(helper), Ok(()));
        // And a query before the greeting.
        let (_, name) = id("a2");
        let helper = serving(&name, std::process::id(), Source::Synthetic(10));
        let pipe = connect(&name).unwrap();
        assert!(pipe.write_all(&Request::Query(1, "x".into()).encode()));
        assert_eq!(finish(helper), Ok(()));
    }

    #[test]
    fn the_pipe_lets_in_this_user_alone_and_nobody_remote() {
        let (id, name) = id("b1");
        let me = pipe::open_process(std::process::id()).unwrap();
        let (_, sid) = pipe::user(&me).unwrap();
        let server = Pipe::server(&name, &sid).unwrap();
        assert!(Pipe::server(&name, &sid).is_err(), "the name is taken: no second instance");
        // Through the network redirector, even to this machine, a client counts as remote. The control pipe, which does
        // not reject remote clients, shows that this route works here at all.
        let control = format!(r"\\.\pipe\pebl-test-control-{id}");
        let wide = pipe::wide(&control);
        let open = pipe::Handle(unsafe { CreateNamedPipeW(PCWSTR(wide.as_ptr()), PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE, 1, 512, 512, 0, None) });
        assert!(!open.0.is_invalid());
        let reachable = Pipe::client(&control.replace(r"\\.\", r"\\localhost\")).is_ok();
        let remote = Pipe::client(&format!(r"\\localhost\pipe\pebl-search-{id}"));
        assert!(remote.is_err(), "a remote client connected");
        println!("remote route works for the control pipe: {reachable}; ours refused it with error {}", remote.err().unwrap());
        let client = Pipe::client(&name).unwrap();
        let sddl = unsafe {
            let wanted = DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            GetSecurityInfo(client.raw(), SE_KERNEL_OBJECT, wanted, None, None, None, None, Some(&mut descriptor)).ok().unwrap();
            let mut text = PWSTR::null();
            ConvertSecurityDescriptorToStringSecurityDescriptorW(descriptor, SDDL_REVISION_1, wanted, &mut text, None).unwrap();
            let out = text.to_string().unwrap();
            LocalFree(Some(HLOCAL(text.0.cast())));
            LocalFree(Some(HLOCAL(descriptor.0)));
            out
        };
        assert!(sddl.starts_with("D:P(A;;"), "{sddl}");
        assert_eq!(sddl.matches("(A;").count(), 1, "one entry only: {sddl}");
        assert!(sddl.contains(&sid) && sddl.contains("(ML;;NW;;;ME)"), "{sddl}");
        drop(server);
    }

    #[test]
    fn only_the_launching_process_is_served() {
        // Another program as the parent: refused before any pipe exists.
        let mut other = Command::new("cmd").args(["/c", "pause"]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
        assert_eq!(serve(&id("c1").1, other.id(), Source::Synthetic(1)), Err(ERROR_ACCESS_DENIED));
        other.kill().unwrap();
        other.wait().unwrap();
        // A copy of this program is the parent, and someone else (this process) connects: turned away.
        let mut parent = child("child_sleeps", &[("PEBL_CHILD", "1".into())]);
        let (_, name) = id("c2");
        let helper = serving(&name, parent.id(), Source::Synthetic(1));
        let intruder = connect(&name).unwrap();
        let _ = intruder.write_all(&Request::Hello(proto::VERSION).encode());
        assert!(intruder.read_frame(proto::MAX_TO_APP).is_none(), "the intruder was answered");
        assert!(!helper.is_finished(), "it keeps waiting for its parent");
        // The parent exits before connecting.
        parent.kill().unwrap();
        parent.wait().unwrap();
        assert_eq!(finish(helper), Err(ERROR_ACCESS_DENIED));
    }

    #[test]
    fn exits_when_the_app_process_dies() {
        let (_, name) = id("d1");
        let mut app = child("child_client", &[("PEBL_CHILD_PIPE", name.clone())]);
        let helper = serving(&name, app.id(), Source::Synthetic(500));
        std::thread::sleep(Duration::from_secs(1));
        assert!(!helper.is_finished() && app.try_wait().unwrap().is_none(), "connected and waiting");
        app.kill().unwrap();
        app.wait().unwrap();
        assert_eq!(finish(helper), Ok(()));
    }

    /// The helper as another process, launched through the client.
    fn separate(synthetic: Option<usize>) -> (Client, Receiver<Event>, std::sync::Arc<std::sync::Mutex<Option<Child>>>) {
        let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let started = slot.clone();
        let launch: Launcher = Box::new(move |arguments| {
            let mut parts = arguments.split(' ').skip(1);
            let (id, parent) = (parts.next().unwrap(), parts.next().unwrap());
            let mut env = vec![("PEBL_CHILD_PIPE", pipe_name(id).unwrap()), ("PEBL_CHILD_PARENT", parent.to_owned())];
            env.extend(synthetic.map(|n| ("PEBL_CHILD_SYNTHETIC", n.to_string())));
            let child = child("child_helper", &env);
            let pid = child.id();
            *started.lock().unwrap() = Some(child);
            Ok(Process { pid, handle: pipe::open_process(pid)? })
        });
        let (tx, rx) = channel();
        let tx = std::sync::Mutex::new(tx);
        (Client::start(launch, move |e| drop(tx.lock().unwrap().send(e))), rx, slot)
    }

    #[test]
    fn without_rights_the_volumes_fail_and_it_says_so() {
        if unsafe { IsUserAnAdmin() }.as_bool() {
            println!("skipped: elevated (this test must not read real volumes)");
            return;
        }
        let (_client, events, _child) = separate(None);
        let end = until(&events, |e| matches!(e, Event::Message(Response::Failed(_)) | Event::LaunchFailed(_) | Event::Gone));
        assert!(matches!(end, Event::Message(Response::Failed(ERROR_ACCESS_DENIED))), "{end:?}");
    }

    #[test]
    fn a_killed_helper_is_noticed() {
        let (_client, events, helper) = separate(Some(1000));
        until(&events, |e| matches!(e, Event::Message(Response::Ready)));
        let mut child = helper.lock().unwrap().take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        until(&events, |e| matches!(e, Event::Gone));
    }

    /// `cargo test --release --lib -- --ignored --nocapture --exact search::win::helper::tests::drive_speed`
    #[test]
    #[ignore = "measurement"]
    fn drive_speed() {
        for files in [1_000_000, 3_000_000] {
            let begun = Instant::now();
            let (client, events, helper) = separate(Some(files));
            until(&events, |e| matches!(e, Event::Message(Response::Ready)));
            let ready = begun.elapsed();
            let Event::Message(Response::Status(status)) = until(&events, |e| matches!(e, Event::Message(Response::Status(s)) if !s.indexing)) else { panic!() };
            let pid = helper.lock().unwrap().as_ref().unwrap().id();
            std::thread::sleep(Duration::from_secs(2));
            let memory = Command::new("powershell").args(["-NoProfile", "-Command", &format!("$p = Get-Process -Id {pid}; '{{0:N1}} MB private, {{1}} threads' -f ($p.PrivateMemorySize64 / 1MB), $p.Threads.Count")]).output().unwrap();
            println!("{files} files: {} entries, index+table {} bytes = {:.1} B/entry, ready in {:.0} ms, helper process {}", status.files, status.bytes, status.bytes as f64 / status.files as f64, ready.as_secs_f64() * 1000.0, String::from_utf8_lossy(&memory.stdout).trim());
            client.send(Request::Open(true));
            let (mut times, mut generation) = (Vec::new(), 0);
            for _ in 0..3 {
                for text in ["report", "budget 2024", "rpt24", "photo_final.png", "zqxv", "meeting notes"] {
                    for n in 1..=text.len() {
                        generation += 1;
                        let asked = Instant::now();
                        client.send(Request::Query(generation, text[..n].into()));
                        until(&events, |e| matches!(e, Event::Message(Response::Results(g, _)) if *g == generation));
                        times.push(asked.elapsed().as_secs_f64() * 1000.0);
                    }
                    generation += 1;
                    client.send(Request::Query(generation, String::new()));
                    until(&events, |e| matches!(e, Event::Message(Response::Results(g, _)) if *g == generation));
                }
            }
            times.sort_by(f64::total_cmp);
            let at = |p: usize| times[(times.len() - 1) * p / 100];
            println!("  {} keystrokes, process to process: median {:.2} ms, p95 {:.2} ms, p99 {:.2} ms, max {:.2} ms", times.len(), at(50), at(95), at(99), at(100));
            // A new first letter after each reset is the slow case: no earlier matches to narrow.
            let mut cold = Vec::new();
            for letter in ["r", "e", "a", "t", "o", "n", "s", "p"] {
                generation += 1;
                client.send(Request::Query(generation, String::new()));
                until(&events, |e| matches!(e, Event::Message(Response::Results(g, _)) if *g == generation));
                generation += 1;
                let asked = Instant::now();
                client.send(Request::Query(generation, letter.into()));
                until(&events, |e| matches!(e, Event::Message(Response::Results(g, _)) if *g == generation));
                cold.push(asked.elapsed().as_secs_f64() * 1000.0);
            }
            cold.sort_by(f64::total_cmp);
            println!("  first letter (everything scanned): median {:.2} ms, max {:.2} ms", cold[cold.len() / 2], cold[cold.len() - 1]);
        }
    }
}
