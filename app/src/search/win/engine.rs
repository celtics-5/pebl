//! The resident search thread. It owns the index and sleeps on one completion port, woken by folder changes and by
//! commands; it waits with a timeout only while a rescan is waiting out its debounce (or, panel open, to report
//! indexing progress). Walks run on short-lived background threads, one at a time.

use super::{
    roots::{self, Root},
    watch::{self, Watch},
};
use crate::search::{
    Row, Status,
    changes::{self, Probe},
    exclude::Exclusions,
    index::{APP, DIR, Index},
    rank::{self, Searcher},
    walk,
};
use std::{
    collections::HashMap,
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
        mpsc::{Receiver, Sender, SyncSender, channel, sync_channel},
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{CloseHandle, ERROR_NOTIFY_ENUM_DIR, HANDLE, INVALID_HANDLE_VALUE},
    System::{
        IO::{CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED, PostQueuedCompletionStatus},
        Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN},
    },
};

/// A rescan waits for this much quiet, but no longer than `DEBOUNCE_CAP` after it was first asked for.
const DEBOUNCE: Duration = Duration::from_millis(300);
const DEBOUNCE_CAP: Duration = Duration::from_secs(2);
const PROGRESS: Duration = Duration::from_millis(250);
/// A shown list is searched again for file changes at most this often.
const AGAIN: Duration = Duration::from_millis(500);
/// More changes than this in one read: walking the root again is cheaper than looking each one up.
const BURST: usize = 512;
/// Changes kept for replay while their folder is being walked; past it the folder is walked again.
const REPLAY: usize = 4096;
/// Completion key of a command wake-up (watches count from 1).
const WAKE: usize = 0;

#[derive(Clone, Default)]
pub struct Config {
    pub folders: Vec<String>,
    pub excluded: Vec<String>,
    /// Index exactly these drives instead of the user folders (the ones Full Drive leaves to the app).
    pub drives: Option<Vec<PathBuf>>,
    /// Test hook: pause before listening again, to force an overflow.
    pub rearm_delay: Option<Duration>,
    /// Test hook: pause this long per folder walked, so the first pass can be seen.
    pub walk_delay: Option<Duration>,
}

pub enum Reply {
    Results { generation: u64, rows: Vec<Row> },
    Status(Status),
}

enum Cmd {
    Query(u64, String),
    Open(bool),
    Configure(Config),
    Rebuild,
    Report,
    /// A walker opened a root's watch and waits until it listens.
    Opened { epoch: u64, slot: usize, handle: isize, ack: SyncSender<()> },
    Walked { epoch: u64, index: Option<Index> },
    Quit,
}

/// The app's handle on the engine. Dropping it ends the thread.
pub struct Engine {
    tx: Sender<Cmd>,
    port: isize,
    latest: Arc<AtomicU64>,
}

fn wake(port: isize) {
    unsafe {
        let _ = PostQueuedCompletionStatus(HANDLE(port as *mut _), 0, WAKE, None);
    }
}

impl Engine {
    /// Starts indexing at once; `reply` is called on the engine thread.
    pub fn start(config: Config, reply: impl Fn(Reply) + Send + 'static) -> Option<Engine> {
        let port = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, None, 0, 1) }.ok()?.0 as isize;
        let (tx, rx) = channel();
        let latest = Arc::new(AtomicU64::new(0));
        let (inner_tx, inner_latest) = (tx.clone(), latest.clone());
        let spawned = std::thread::Builder::new().name("pebl-search".into()).spawn(move || {
            let mut state = State::new(inner_tx, port, inner_latest, Box::new(reply));
            state.configure(config);
            state.run(&rx);
        });
        spawned.ok().map(|_| Engine { tx, port, latest })
    }

    fn send(&self, cmd: Cmd) {
        if self.tx.send(cmd).is_ok() {
            wake(self.port);
        }
    }

    /// Asks for the matches of query number `generation` (rising); a search for an older one stops.
    pub fn query(&self, generation: u64, text: String) {
        self.latest.store(generation, Relaxed);
        self.send(Cmd::Query(generation, text));
    }

    /// The panel opened or closed: progress is only reported, and matches only kept, while it is open.
    pub fn set_open(&self, open: bool) {
        self.send(Cmd::Open(open));
    }

    pub fn configure(&self, config: Config) {
        self.send(Cmd::Configure(config));
    }

    pub fn rebuild(&self) {
        self.send(Cmd::Rebuild);
    }

    /// Asks for a fresh status (the settings window opened).
    pub fn report(&self) {
        self.send(Cmd::Report);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.send(Cmd::Quit);
    }
}

struct Slot {
    root: Root,
    exclusions: Exclusions,
    watch: Option<usize>,
    offline: bool,
    /// The watch broke since it last delivered: do not walk again on another failure (no loops).
    failed: bool,
}

struct Job {
    slot: usize,
    /// The folder under the root to walk (empty: the root itself).
    folder: PathBuf,
    /// Part of the first pass or a rebuild (shown as indexing).
    first: bool,
    asked: Instant,
    due: Instant,
}

struct Running {
    job: Job,
    /// Changes under it that arrived meanwhile.
    replay: Vec<(u32, PathBuf)>,
    again: bool,
}

struct State {
    tx: Sender<Cmd>,
    port: isize,
    latest: Arc<AtomicU64>,
    reply: Box<dyn Fn(Reply) + Send>,
    config: Config,
    index: Index,
    slots: Vec<Slot>,
    watches: HashMap<usize, (usize, Watch)>,
    /// Watches being cancelled: kept until their read ends.
    closing: HashMap<usize, Watch>,
    next_key: usize,
    queue: Vec<Job>,
    running: Option<Running>,
    /// Bumped by every reconfiguration: older walkers stop and their messages are ignored.
    epoch: Arc<AtomicU64>,
    seen: Arc<AtomicUsize>,
    searcher: Searcher,
    open: bool,
    /// The last query while open, and the index version it ran against.
    query: Option<(u64, String, u64)>,
    home: Option<PathBuf>,
    reported: Instant,
    searched: Instant,
}

fn probe(path: &Path) -> Option<Probe> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some(Probe { dir: meta.is_dir(), skipped: walk::skipped(&meta) })
}

/// Built-in and user exclusions for one root. The temp folder only counts for roots outside it.
fn exclusions(root: &Path, excluded: &[String]) -> Exclusions {
    let temp = std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Temp"));
    let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    let inside = |t: &Path| lower(root).starts_with(lower(t));
    Exclusions::new(excluded.iter().map(PathBuf::from).chain(temp.filter(|t| !inside(t))))
}

impl State {
    fn new(tx: Sender<Cmd>, port: isize, latest: Arc<AtomicU64>, reply: Box<dyn Fn(Reply) + Send>) -> State {
        State {
            tx,
            port,
            latest,
            reply,
            config: Config::default(),
            index: Index::default(),
            slots: Vec::new(),
            watches: HashMap::new(),
            closing: HashMap::new(),
            next_key: WAKE + 1,
            queue: Vec::new(),
            running: None,
            epoch: Arc::new(AtomicU64::new(0)),
            seen: Arc::new(AtomicUsize::new(0)),
            searcher: Searcher::default(),
            open: false,
            query: None,
            home: roots::home(),
            reported: Instant::now(),
            searched: Instant::now(),
        }
    }

    fn configure(&mut self, config: Config) {
        self.epoch.fetch_add(1, Relaxed);
        self.running = None;
        self.queue.clear();
        self.close_all();
        self.index.reset();
        self.searcher.forget();
        let found = match &config.drives {
            Some(drives) => roots::drives(drives, &config.excluded),
            None => roots::roots(&config.folders, &config.excluded),
        };
        self.slots = found
            .into_iter()
            .map(|root| {
                self.index.add_root(root.path.clone(), root.app);
                let mut excluded = config.excluded.clone();
                if root.shallow {
                    // Its folders are walked as roots of their own.
                    excluded.extend(std::fs::read_dir(&root.path).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path().to_string_lossy().into_owned()));
                }
                Slot { exclusions: exclusions(&root.path, &excluded), root, watch: None, offline: false, failed: false }
            })
            .collect();
        self.config = config;
        self.rebuild();
    }

    fn rebuild(&mut self) {
        self.seen.store(0, Relaxed);
        for slot in 0..self.slots.len() {
            self.want(slot, PathBuf::new(), true);
        }
        self.report();
    }

    /// Queues a walk; asking again pushes it back, up to the cap.
    fn want(&mut self, slot: usize, folder: PathBuf, first: bool) {
        let now = Instant::now();
        let delay = if first || !folder.as_os_str().is_empty() { Duration::ZERO } else { DEBOUNCE };
        if let Some(job) = self.queue.iter_mut().find(|j| j.slot == slot && j.folder == folder) {
            job.first |= first;
            job.due = (now + delay).min(job.asked + DEBOUNCE_CAP);
        } else {
            self.queue.push(Job { slot, folder, first, asked: now, due: now + delay });
        }
    }

    /// Starts the first queued walk that is due, if none is running.
    fn start_walk(&mut self) {
        if self.running.is_some() {
            return;
        }
        let now = Instant::now();
        let Some(at) = self.queue.iter().position(|j| j.due <= now) else { return };
        let job = self.queue.remove(at);
        let Some(slot) = self.slots.get(job.slot) else { return };
        let path = if job.folder.as_os_str().is_empty() { slot.root.path.clone() } else { slot.root.path.join(&job.folder) };
        let listen = job.folder.as_os_str().is_empty() && slot.watch.is_none() && roots::watchable(&path);
        let (app, exclusions, n) = (slot.root.app, slot.exclusions.clone(), job.slot);
        let (tx, port, current, seen, delay) = (self.tx.clone(), self.port, self.epoch.clone(), self.seen.clone(), self.config.walk_delay);
        let epoch = current.load(Relaxed);
        let spawned = std::thread::Builder::new().name("pebl-index".into()).spawn(move || {
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
            }
            crate::eco_thread();
            // Listen before looking, so nothing that changes during the walk is missed.
            if listen && let Some(handle) = watch::open(&path) {
                let (ack, done) = sync_channel(1);
                if tx.send(Cmd::Opened { epoch, slot: n, handle, ack }).is_ok() {
                    wake(port);
                    let _ = done.recv();
                }
            }
            let index = walk::walk(&path, app, &exclusions, &seen, &|| {
                if let Some(delay) = delay {
                    std::thread::sleep(delay);
                }
                current.load(Relaxed) != epoch
            });
            if tx.send(Cmd::Walked { epoch, index }).is_ok() {
                wake(port);
            }
        });
        if spawned.is_ok() {
            self.running = Some(Running { job, replay: Vec::new(), again: false });
        }
    }

    fn opened(&mut self, slot: usize, handle: isize) {
        let key = self.next_key;
        self.next_key += 1;
        // `Watch` owns the handle from here (and closes it if listening fails).
        let deep = self.slots.get(slot).is_none_or(|s| !s.root.shallow);
        let Some(mut watch) = Watch::new(handle, HANDLE(self.port as *mut _), key, deep) else { return };
        if let Some(s) = self.slots.get_mut(slot)
            && watch.arm()
        {
            s.watch = Some(key);
            self.watches.insert(key, (slot, watch));
        }
    }

    fn close_all(&mut self) {
        for key in self.watches.keys().copied().collect::<Vec<_>>() {
            self.close_watch(key);
        }
    }

    fn close_watch(&mut self, key: usize) {
        if let Some((slot, watch)) = self.watches.remove(&key) {
            if let Some(s) = self.slots.get_mut(slot) {
                s.watch = None;
            }
            if watch.cancel() {
                self.closing.insert(key, watch);
            }
        }
    }

    fn walked(&mut self, walked: Option<Index>) {
        let Some(Running { job, replay, again }) = self.running.take() else { return };
        let Some(root) = self.index.root(job.slot) else { return };
        let whole = job.folder.as_os_str().is_empty();
        match walked {
            Some(sub) => {
                if whole {
                    self.slots[job.slot].offline = false;
                }
                match self.index.resolve(root, &job.folder) {
                    Some(at) => {
                        self.index.graft(at, &sub);
                        self.apply(job.slot, &replay);
                    }
                    // The folder was renamed or removed under the walker.
                    None => self.want(job.slot, PathBuf::new(), false),
                }
            }
            None if whole => {
                self.slots[job.slot].offline = true;
                self.index.remove_children(root);
                if let Some(key) = self.slots[job.slot].watch {
                    self.close_watch(key);
                }
            }
            None => {}
        }
        if again {
            self.want(job.slot, job.folder, false);
        }
        if !self.indexing() {
            self.index.shrink();
        }
        self.report();
    }

    fn indexing(&self) -> bool {
        self.queue.iter().any(|j| j.first) || self.running.as_ref().is_some_and(|r| r.job.first)
    }

    fn report(&mut self) {
        self.reported = Instant::now();
        (self.reply)(Reply::Status(Status {
            files: self.index.files(),
            bytes: self.index.bytes(),
            indexing: self.indexing(),
            scanned: self.seen.load(Relaxed),
            offline: self.slots.iter().filter(|s| s.offline).count(),
            frozen: 0,
        }));
    }

    /// Applies changes under a root, holding back those inside a folder that is being walked right now.
    fn apply(&mut self, slot: usize, changed: &[(u32, PathBuf)]) {
        let Some(root) = self.index.root(slot) else { return };
        let mut now = Vec::with_capacity(changed.len());
        for change in changed {
            match &mut self.running {
                Some(r) if r.job.slot == slot && (r.job.folder.as_os_str().is_empty() || (change.1.starts_with(&r.job.folder) && change.1 != r.job.folder)) => {
                    if r.replay.len() < REPLAY {
                        r.replay.push(change.clone());
                    } else {
                        r.again = true;
                    }
                }
                _ => now.push(change.clone()),
            }
        }
        let s = &self.slots[slot];
        let out = changes::apply(&mut self.index, root, &s.root.path, &now, &s.exclusions, probe);
        for folder in out.walk {
            self.want(slot, folder, false);
        }
        if out.rescan {
            self.want(slot, PathBuf::new(), false);
        }
    }

    /// A watch's read ended.
    fn changed(&mut self, key: usize, length: usize, error: Option<windows::core::Error>) {
        if self.closing.remove(&key).is_some() {
            return;
        }
        let Some((slot, watch)) = self.watches.get_mut(&key) else { return };
        let slot = *slot;
        let overflow = error.as_ref().map_or(length == 0, |e| e.code() == ERROR_NOTIFY_ENUM_DIR.to_hresult());
        if error.is_some() && !overflow {
            // The folder was deleted or the drive went away. (No read is pending: dropping closes it.)
            self.watches.remove(&key);
            self.slots[slot].watch = None;
            if !std::mem::replace(&mut self.slots[slot].failed, true) {
                self.want(slot, PathBuf::new(), false);
            }
            return;
        }
        let records = if overflow { None } else { changes::parse(watch.bytes(length)) };
        if let Some(delay) = self.config.rearm_delay {
            std::thread::sleep(delay);
        }
        if !watch.arm() {
            self.watches.remove(&key);
            self.slots[slot].watch = None;
        }
        self.slots[slot].failed = false;
        match records {
            Some(records) if records.len() <= BURST => {
                let changed: Vec<(u32, PathBuf)> = records.into_iter().map(|(a, name)| (a, PathBuf::from(OsString::from_wide(&name)))).collect();
                // A folder came or went in the profile: the set of roots changed.
                let base = &self.slots[slot].root.path;
                if self.slots[slot].root.shallow && changed.iter().any(|(_, p)| base.join(p).is_dir() || self.slots.iter().any(|s| s.root.path == base.join(p))) {
                    self.configure(self.config.clone());
                    return;
                }
                self.apply(slot, &changed);
            }
            // Lost, malformed or too many: walk the root again.
            _ => self.want(slot, PathBuf::new(), false),
        }
    }

    fn row(&self, found: crate::search::rank::Match) -> Option<Row> {
        let id = found.id;
        let path = self.index.path(id)?;
        let name = path.file_name()?.to_string_lossy().into_owned();
        let shortcut = self.index.flags(id) & APP != 0 && rank::is_shortcut(name.as_bytes());
        let name = if shortcut { name[..name.len() - 4].to_owned() } else { name };
        let parent = path.parent()?;
        let shown = self.home.as_deref().and_then(|h| parent.strip_prefix(h).ok()).filter(|p| !p.as_os_str().is_empty()).unwrap_or(parent);
        Some(Row { score: found.score, name, parent: shown.to_string_lossy().into_owned(), dir: self.index.flags(id) & DIR != 0, path })
    }

    fn search(&mut self) {
        let Some((generation, text, _)) = self.query.clone() else { return };
        let latest = &self.latest;
        let Some(ids) = self.searcher.search(&self.index, &text, || latest.load(Relaxed) != generation) else { return };
        let mut rows: Vec<Row> = ids.into_iter().filter_map(|found| self.row(found)).collect();
        // Equal matches: what changed this week first (25 lookups at most, nothing stored).
        let week = std::time::SystemTime::now() - Duration::from_secs(7 * 24 * 3600);
        rows.sort_by_cached_key(|r| (std::cmp::Reverse(r.score), std::fs::metadata(&r.path).and_then(|m| m.modified()).map_or(true, |t| t < week)));
        if let Some(q) = &mut self.query {
            q.2 = self.index.version;
        }
        self.searched = Instant::now();
        (self.reply)(Reply::Results { generation, rows });
    }

    fn command(&mut self, cmd: Cmd) -> bool {
        let current = self.epoch.load(Relaxed);
        match cmd {
            Cmd::Query(generation, text) => {
                if generation == self.latest.load(Relaxed) {
                    self.query = Some((generation, text, 0));
                    self.search();
                }
            }
            Cmd::Open(open) => {
                self.open = open;
                if open {
                    // Folders without a working watch are looked at again.
                    for slot in 0..self.slots.len() {
                        if self.slots[slot].watch.is_none() && self.running.as_ref().is_none_or(|r| r.job.slot != slot) && !self.queue.iter().any(|j| j.slot == slot) {
                            self.want(slot, PathBuf::new(), false);
                        }
                    }
                    self.report();
                } else {
                    self.query = None;
                    self.searcher.forget();
                }
            }
            Cmd::Configure(config) => self.configure(config),
            Cmd::Rebuild => self.rebuild(),
            Cmd::Report => self.report(),
            Cmd::Opened { epoch, slot, handle, ack } => {
                if epoch == current {
                    self.opened(slot, handle);
                } else {
                    unsafe {
                        let _ = CloseHandle(HANDLE(handle as *mut _));
                    }
                }
                let _ = ack.send(());
            }
            Cmd::Walked { epoch, index } => {
                if epoch == current {
                    self.walked(index);
                }
            }
            Cmd::Quit => return false,
        }
        true
    }

    /// The index changed under a shown result list.
    fn stale(&self) -> bool {
        self.query.as_ref().is_some_and(|q| q.2 != self.index.version)
    }

    /// How long to sleep: forever unless a walk is waiting out its debounce, progress is to be shown or a changed list
    /// is to be searched again.
    fn timeout(&self) -> u32 {
        let now = Instant::now();
        let walk = self.running.is_none().then(|| self.queue.iter().map(|j| j.due).min()).flatten();
        let progress = (self.open && self.indexing()).then(|| self.reported + PROGRESS);
        let again = self.stale().then(|| self.searched + AGAIN);
        walk.into_iter().chain(progress).chain(again).min().map_or(u32::MAX, |at| at.saturating_duration_since(now).as_millis() as u32 + 1)
    }

    fn run(&mut self, rx: &Receiver<Cmd>) {
        loop {
            self.start_walk();
            if self.stale() && self.searched.elapsed() >= AGAIN {
                self.search();
            }
            let (mut length, mut key, mut overlapped) = (0u32, 0usize, std::ptr::null_mut::<OVERLAPPED>());
            let got = unsafe { GetQueuedCompletionStatus(HANDLE(self.port as *mut _), &mut length, &mut key, &mut overlapped, self.timeout()) };
            if key != WAKE && !overlapped.is_null() {
                self.changed(key, length as usize, got.err());
            }
            while let Ok(cmd) = rx.try_recv() {
                if !self.command(cmd) {
                    return self.shutdown();
                }
            }
            if self.open && self.indexing() && self.reported.elapsed() >= PROGRESS {
                self.report();
            }
        }
    }

    /// Ends every read before its buffer is freed.
    fn shutdown(&mut self) {
        self.epoch.fetch_add(1, Relaxed);
        self.close_all();
        while !self.closing.is_empty() {
            let (mut length, mut key, mut overlapped) = (0u32, 0usize, std::ptr::null_mut::<OVERLAPPED>());
            let _ = unsafe { GetQueuedCompletionStatus(HANDLE(self.port as *mut _), &mut length, &mut key, &mut overlapped, 1000) };
            if overlapped.is_null() && key == 0 {
                // Timed out: leak what is left rather than free a buffer in use.
                self.closing.drain().for_each(|(_, w)| std::mem::forget(w));
            } else {
                self.closing.remove(&key);
            }
        }
        // The port stays open: a walker finishing late may still post to it.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::mpsc::Receiver};

    struct Search {
        engine: Engine,
        replies: Receiver<Reply>,
        asked: AtomicU64,
    }

    impl Search {
        fn start(root: &Path, rearm_delay: Option<Duration>) -> Search {
            let (tx, replies) = channel();
            let config = Config { folders: vec![root.to_string_lossy().into_owned()], rearm_delay, ..Config::default() };
            let engine = Engine::start(config, move |r| drop(tx.send(r))).unwrap();
            engine.set_open(true);
            let search = Search { engine, replies, asked: AtomicU64::new(0) };
            search.status(|s| !s.indexing);
            search
        }

        fn ask(&self, query: &str) -> u64 {
            let generation = self.asked.fetch_add(1, Relaxed) + 1;
            self.engine.query(generation, query.into());
            generation
        }

        fn status(&self, wanted: impl Fn(Status) -> bool) -> Status {
            let end = Instant::now() + Duration::from_secs(120);
            loop {
                if let Reply::Status(s) = self.replies.recv_timeout(end.saturating_duration_since(Instant::now())).expect("a status in time")
                    && wanted(s)
                {
                    return s;
                }
            }
        }

        fn results(&self, generation: u64) -> Vec<Row> {
            loop {
                if let Reply::Results { generation: g, rows } = self.replies.recv_timeout(Duration::from_secs(20)).expect("results in time")
                    && g >= generation
                {
                    return rows;
                }
            }
        }

        /// Asks until the names found (sorted) are `wanted`.
        fn until(&self, query: &str, wanted: &[&str]) {
            let end = Instant::now() + Duration::from_secs(20);
            loop {
                let mut got: Vec<String> = self.results(self.ask(query)).into_iter().map(|r| r.name).collect();
                got.sort();
                if got == wanted {
                    return;
                }
                assert!(Instant::now() < end, "{query}: {got:?}, wanted {wanted:?}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pebl-search-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn follows_the_folder() {
        let base = scratch("live");
        let root = base.join("root");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/pebl-alpha.txt"), b"").unwrap();
        let s = Search::start(&root, None);
        s.until("pebl-", &["pebl-alpha.txt"]);
        fs::write(root.join("pebl-beta.txt"), b"").unwrap();
        s.until("pebl-", &["pebl-alpha.txt", "pebl-beta.txt"]);
        fs::rename(root.join("pebl-beta.txt"), root.join("sub/pebl-gamma.txt")).unwrap();
        s.until("pebl-", &["pebl-alpha.txt", "pebl-gamma.txt"]);
        // A renamed folder carries its contents.
        fs::rename(root.join("sub"), root.join("renamed")).unwrap();
        s.until("renamed", &["renamed"]);
        let rows = s.results(s.ask("gamma"));
        assert_eq!(rows[0].path, root.join("renamed").join("pebl-gamma.txt"));
        // A folder moved in is walked; moved out, it is dropped with its contents.
        fs::create_dir_all(base.join("outside/deep")).unwrap();
        fs::write(base.join("outside/deep/pebl-delta.txt"), b"").unwrap();
        fs::rename(base.join("outside"), root.join("inside")).unwrap();
        s.until("pebl-", &["pebl-alpha.txt", "pebl-delta.txt", "pebl-gamma.txt"]);
        fs::rename(root.join("inside"), base.join("outside")).unwrap();
        s.until("pebl-", &["pebl-alpha.txt", "pebl-gamma.txt"]);
        fs::create_dir_all(root.join("node_modules")).unwrap();
        fs::write(root.join("node_modules/pebl-noise.txt"), b"").unwrap();
        fs::remove_file(root.join("renamed/pebl-gamma.txt")).unwrap();
        s.until("pebl-", &["pebl-alpha.txt"]);
        // The root goes away (offline, no crash) and comes back with a rebuild.
        fs::remove_dir_all(&root).unwrap();
        s.status(|st| st.offline == 1);
        s.until("pebl-", &[]);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("pebl-back.txt"), b"").unwrap();
        s.engine.rebuild();
        s.until("pebl-", &["pebl-back.txt"]);
        fs::write(root.join("pebl-more.txt"), b"").unwrap();
        s.until("pebl-", &["pebl-back.txt", "pebl-more.txt"]);
        drop(s);
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn recovers_from_lost_changes() {
        let root = scratch("burst");
        let s = Search::start(&root, Some(Duration::from_millis(200)));
        // Long names and a slow reader overflow the 64 KiB buffer.
        let name = |n: usize| format!("pebl-burst-{}-{n:05}.txt", "x".repeat(120));
        for n in 0..4000 {
            fs::write(root.join(name(n)), b"").unwrap();
        }
        s.status(|st| st.files == 4000);
        drop(s);
        fs::remove_dir_all(&root).ok();
    }

    /// `PEBL_BENCH_ROOT=<synthetic tree> cargo test --release --lib -- --ignored --nocapture engine_speed`
    #[test]
    #[ignore = "needs a synthetic tree"]
    fn engine_speed() {
        let root = PathBuf::from(std::env::var_os("PEBL_BENCH_ROOT").expect("PEBL_BENCH_ROOT"));
        let begun = Instant::now();
        let s = Search::start(&root, None);
        let walked = begun.elapsed();
        s.engine.rebuild();
        let status = s.status(|st| !st.indexing);
        println!("files {} | index {} bytes = {:.1} B/entry | first pass {:.0} ms", status.files, status.bytes, status.bytes as f64 / status.files as f64, walked.as_secs_f64() * 1000.0);
        std::thread::sleep(Duration::from_millis(500));
        while s.replies.try_recv().is_ok() {}
        // Typed one character at a time, as in the panel.
        let mut times = Vec::new();
        for _ in 0..5 {
            for text in ["report", "budget 2024", "rpt24", "photo_final.png", "zqxv", "meeting notes"] {
                for n in 1..=text.len() {
                    let asked = Instant::now();
                    s.results(s.ask(&text[..n]));
                    times.push(asked.elapsed().as_secs_f64() * 1000.0);
                }
                s.results(s.ask(""));
            }
        }
        times.sort_by(f64::total_cmp);
        let at = |p: usize| times[(times.len() - 1) * p / 100];
        println!("{} keystrokes, query to results: median {:.2} ms, p95 {:.2} ms, p99 {:.2} ms, max {:.2} ms", times.len(), at(50), at(95), at(99), at(100));
        // Keys faster than the search: stale ones are dropped and the last one is answered.
        let mut stale = Vec::new();
        for _ in 0..50 {
            let asked = Instant::now();
            for n in 1..6 {
                s.ask(&"report"[..n]);
            }
            let last = s.ask("report");
            s.results(last);
            stale.push(asked.elapsed().as_secs_f64() * 1000.0);
        }
        stale.sort_by(f64::total_cmp);
        println!("6 keys at once, last answered: median {:.2} ms, max {:.2} ms", stale[25], stale[49]);
    }
}
