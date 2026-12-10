//! Local clipboard history.
//!
//! * Capture is event-driven: a hidden message-only window subscribes with
//!   `AddClipboardFormatListener` and is woken by `WM_CLIPBOARDUPDATE`. There is no polling, and while
//!   monitoring is paused the subscription is removed, so the clipboard is not even read.
//! * Text (plain, with HTML / RTF kept alongside for faithful restores), images (PNG preferred, else DIB) and
//!   copied files (as their paths) are captured. Anything else (custom formats, oversized or unsupported bitmaps)
//!   is skipped, and the panel says so. Content that
//!   source apps flag as sensitive (password managers, private browser windows) is stored like everything else,
//!   because the user asked for every copy to be captured; pause monitoring to keep something out.
//! * Everything stays on this machine: `history.json` plus one PNG per image in the app data folder.
//!   Images are only read back from disk when restored; the list keeps small thumbnails in memory.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicIsize, AtomicU32, AtomicU64, Ordering},
        mpsc::{self, Sender},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

/// What changed in the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    Changed,
    Settings,
}

static NOTIFY: OnceLock<Box<dyn Fn(Notice) + Send + Sync>> = OnceLock::new();

fn notify(notice: Notice) {
    if let Some(f) = NOTIFY.get() {
        f(notice);
    }
}

const MAX_TEXT_CHARS: usize = 1_000_000;
const MAX_RICH_BYTES: usize = 512 * 1024;
const MAX_IMAGE_PIXELS: u64 = 40_000_000;
const THUMB_EDGE: u32 = 96;
/// The hover preview's longest edge (kept as `img/<id>.preview.png`).
const PREVIEW_EDGE: u32 = 360;
static DIR: OnceLock<PathBuf> = OnceLock::new();
const LIMITS: [usize; 4] = [25, 50, 100, 200];

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Text,
    Image,
    /// Files copied in Explorer (and similar): `text` holds their full paths, one per line.
    Files,
}

#[derive(Serialize, Deserialize, Clone)]
struct Entry {
    id: u64,
    kind: Kind,
    pinned: bool,
    ts: u64,
    hash: u64,
    text: Option<String>,
    /// Only present in old history files (inline body); `migrate_rich` moves it to `img/<id>.html` on load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    html: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rtf: Option<String>,
    /// The rich bodies live in `img/<id>.html` / `img/<id>.rtf` and are read only when the entry is copied back.
    #[serde(default)]
    has_html: bool,
    #[serde(default)]
    has_rtf: bool,
    width: u32,
    height: u32,
    /// The app the copy came from (its product name), when known.
    #[serde(default, with = "arc_str", skip_serializing_if = "Option::is_none")]
    source: Option<Arc<str>>,
    // Derived at load/add time so listing and searching never recount or reallocate.
    #[serde(skip)]
    preview: String,
    #[serde(skip)]
    chars: usize,
    #[serde(skip)]
    lines: usize,
}

mod arc_str {
    use super::Arc;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    pub fn serialize<S: Serializer>(value: &Option<Arc<str>>, serializer: S) -> Result<S::Ok, S::Error> {
        value.as_deref().serialize(serializer)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Arc<str>>, D::Error> {
        Ok(Option::<String>::deserialize(deserializer)?.map(Arc::from))
    }
}

impl Entry {
    fn derive(&mut self) {
        let text = self.text.as_deref().unwrap_or("");
        if self.kind == Kind::Files {
            // File names, not full paths, read best in a row; `lines` counts the files.
            let names: Vec<&str> = text.lines().map(|p| p.rsplit(['\\', '/']).find(|s| !s.is_empty()).unwrap_or(p)).collect();
            self.preview = names.join(", ").chars().take(240).collect();
            self.chars = text.chars().count();
            self.lines = names.len();
            return;
        }
        let head: String = text.chars().take(240).collect();
        self.preview = head.split_whitespace().collect::<Vec<_>>().join(" ");
        self.chars = text.chars().count();
        self.lines = if text.is_empty() { 0 } else { text.lines().count() };
    }
}

/// history.json; borrows the entries when saving.
#[derive(Serialize, Deserialize)]
struct Saved<'a> {
    next_id: u64,
    paused: bool,
    #[serde(default)]
    skip_private: bool,
    limit: usize,
    entries: std::borrow::Cow<'a, [Entry]>,
}

/// What the frontend gets for a row; long text is cut so the list stays light.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub id: u64,
    pub kind: Kind,
    pub preview: String,
    pub chars: usize,
    pub lines: usize,
    pub pinned: bool,
    pub ts: u64,
    pub width: u32,
    pub height: u32,
    pub rich: bool,
    pub source: Option<Arc<str>>,
    /// Copied files: the first one's full path (for its shell icon). In memory only, as the entry is.
    pub path: Option<Arc<str>>,
}

/// The last copy that was deliberately not stored, so the panel can say why.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct SkipInfo {
    pub reason: &'static str,
    pub ts: u64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Settings {
    pub paused: bool,
    /// Copies the source app marks as private (password managers, private windows) are not stored.
    pub skip_private: bool,
    pub limit: usize,
    pub last_skip: Option<SkipInfo>,
    /// The history has no entries (whatever the search shows).
    pub empty: bool,
}

/// Something read off the Windows clipboard, before it becomes an entry.
enum Captured {
    Text { text: String, html: Option<String>, rtf: Option<String> },
    /// `png`: the source's own PNG, kept as is instead of encoding the pixels again.
    Image { width: u32, height: u32, rgba: Vec<u8>, png: Option<Vec<u8>> },
    Files { paths: Vec<String> },
}

struct Store {
    dir: PathBuf,
    entries: Vec<Entry>, // newest first
    next_id: u64,
    paused: bool,
    limit: usize,
    last_skip: Option<SkipInfo>,
    skip_private: bool,
}

/// Shared handle to the history (clones point at the same store).
#[derive(Clone)]
pub struct Clipboard(Arc<Mutex<Store>>);

pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Identity of a copied item, compared only with the newest entry to skip exact repeats. A word-at-a-time
/// multiply-rotate hash (FxHash style): ~10x faster than SipHash over a multi-megabyte image, and collisions do not
/// matter here because nobody can feed it adversarial input.
fn hash_of(bytes: &[u8]) -> u64 {
    let mut hash = bytes.len() as u64;
    for chunk in bytes.chunks(8) {
        let mut word = [0u8; 8];
        word[..chunk.len()].copy_from_slice(chunk);
        hash = (hash.rotate_left(5) ^ u64::from_le_bytes(word)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    hash
}

impl Clipboard {
    /// A panic elsewhere must not make every later command fail on a poisoned lock.
    fn lock(&self) -> MutexGuard<'_, Store> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn load(dir: PathBuf) -> Self {
        let _ = DIR.set(dir.clone());
        let saved: Option<Saved> = fs::read(dir.join("history.json")).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let mut migrated = false;
        let saved = saved.map(|mut saved| {
            for entry in saved.entries.to_mut() {
                migrated |= migrate_rich(&dir, entry);
                entry.derive();
            }
            remove_orphan_images(&dir, &saved.entries);
            saved
        });
        let store = match saved {
            Some(saved) => Store {
                dir,
                entries: saved.entries.into_owned(),
                next_id: saved.next_id,
                paused: saved.paused,
                limit: if LIMITS.contains(&saved.limit) { saved.limit } else { 50 },
                last_skip: None,
                skip_private: saved.skip_private,
            },
            None => Store { dir, entries: Vec::new(), next_id: 1, paused: false, limit: 50, last_skip: None, skip_private: false },
        };
        let clip = Clipboard(Arc::new(Mutex::new(store)));
        if migrated {
            clip.lock().save(); // old inline bodies are safely in files now; shrink history.json
        }
        clip
    }
}

fn rich_path(dir: &Path, id: u64, ext: &str) -> PathBuf {
    dir.join("img").join(format!("{id}.{ext}"))
}

/// The stored html and rtf bodies of an entry (`flags`: has_html, has_rtf).
fn read_rich(dir: &Path, id: u64, flags: (bool, bool)) -> (Option<String>, Option<String>) {
    let read = |flag: bool, ext: &str| if flag { fs::read_to_string(rich_path(dir, id, ext)).ok() } else { None };
    (read(flags.0, "html"), read(flags.1, "rtf"))
}

/// Old files kept html/rtf inline: write them next to the images first, and only then forget the inline copy
/// (a failed write keeps it in memory and in the next save). Returns true if anything moved.
fn migrate_rich(dir: &Path, entry: &mut Entry) -> bool {
    let mut moved = false;
    for (body, flag, ext) in [(&mut entry.html, &mut entry.has_html, "html"), (&mut entry.rtf, &mut entry.has_rtf, "rtf")] {
        if let Some(content) = body.as_deref() {
            if fs::create_dir_all(dir.join("img")).is_ok() && fs::write(rich_path(dir, entry.id, ext), content).is_ok() {
                *body = None;
                *flag = true;
                moved = true;
            }
        }
    }
    moved
}

/// Files no entry points to (left behind by a crash between writing a file and saving the list).
fn remove_orphan_images(dir: &Path, entries: &[Entry]) {
    let Ok(files) = fs::read_dir(dir.join("img")) else { return };
    for file in files.flatten() {
        let path = file.path();
        let id = path.file_stem().and_then(|stem| stem.to_str()).and_then(|stem| stem.split('.').next()?.parse::<u64>().ok());
        let entry = id.and_then(|id| entries.iter().find(|e| e.id == id));
        let referenced = entry.is_some_and(|e| match path.extension().and_then(|x| x.to_str()) {
            Some("png") => e.kind == Kind::Image,
            Some("html") => e.has_html,
            Some("rtf") => e.has_rtf,
            _ => true,
        });
        if !referenced && path.extension().is_some_and(|ext| matches!(ext.to_str(), Some("png" | "html" | "rtf"))) {
            let _ = fs::remove_file(path);
        }
    }
}

/// Last history.json version written; a stale queued job (older sequence) never overwrites a newer write, and the
/// lock makes the writer thread and `flush` share one tmp file safely.
static LAST_WRITTEN: Mutex<u64> = Mutex::new(0);
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Write-then-rename so a crash never leaves a half-written history.
fn write_history(dir: &Path, bytes: &[u8], sequence: u64) {
    let mut last = LAST_WRITTEN.lock().unwrap_or_else(|p| p.into_inner());
    if sequence < *last || fs::create_dir_all(dir).is_err() {
        return;
    }
    *last = sequence;
    let tmp = dir.join("history.json.tmp");
    if fs::write(&tmp, bytes).is_ok() {
        let _ = fs::rename(&tmp, dir.join("history.json"));
    }
}

impl Store {
    fn image_path(&self, id: u64) -> PathBuf {
        rich_path(&self.dir, id, "png")
    }

    fn serialized(&self) -> Option<(Vec<u8>, u64)> {
        let bytes = serde_json::to_vec(&Saved { next_id: self.next_id, paused: self.paused, skip_private: self.skip_private, limit: self.limit, entries: (&self.entries[..]).into() }).ok()?;
        Some((bytes, SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1)) // taken under the store lock, so it follows state order
    }

    /// Serialises under the store lock (fast, in memory) and leaves the disk write to the writer thread, which always
    /// writes the newest queued version: a burst of copies becomes one write, and no command waits on the disk.
    fn save(&self) {
        static WRITER: OnceLock<Sender<(PathBuf, Vec<u8>, u64)>> = OnceLock::new();
        let Some((bytes, sequence)) = self.serialized() else { return };
        let writer = WRITER.get_or_init(|| {
            let (sender, receiver) = mpsc::channel::<(PathBuf, Vec<u8>, u64)>();
            std::thread::spawn(move || {
                crate::eco_thread();
                while let Ok(mut job) = receiver.recv() {
                    while let Ok(newer) = receiver.try_recv() {
                        job = newer;
                    }
                    write_history(&job.0, &job.1, job.2);
                }
            });
            sender
        });
        let _ = writer.send((self.dir.clone(), bytes, sequence));
    }

    fn drop_files(&self, entry: &Entry) {
        if entry.kind == Kind::Image {
            let _ = fs::remove_file(self.image_path(entry.id));
            let _ = fs::remove_file(rich_path(&self.dir, entry.id, "preview.png"));
            let _ = fs::remove_file(rich_path(&self.dir, entry.id, "thumb.png"));
        }
        for (flag, ext) in [(entry.has_html, "html"), (entry.has_rtf, "rtf")] {
            if flag {
                let _ = fs::remove_file(rich_path(&self.dir, entry.id, ext));
            }
        }
    }

    /// Keeps the newest `limit` unpinned entries; pinned ones never count and are never trimmed.
    fn trim(&mut self) {
        let mut kept = 0;
        let mut index = 0;
        while index < self.entries.len() {
            if self.entries[index].pinned {
                index += 1;
            } else if kept < self.limit {
                kept += 1;
                index += 1;
            } else {
                let removed = self.entries.remove(index);
                self.drop_files(&removed);
            }
        }
    }

    fn settings(&self) -> Settings {
        Settings { paused: self.paused, skip_private: self.skip_private, limit: self.limit, last_skip: self.last_skip.clone(), empty: self.entries.is_empty() }
    }

    /// A copy already in the history moves to the top (keeping its pin) instead of being stored twice.
    fn promote(&mut self, kind: Kind, hash: u64) -> bool {
        let Some(at) = self.entries.iter().position(|e| e.kind == kind && e.hash == hash) else { return false };
        self.promote_at(at);
        true
    }
    fn promote_at(&mut self, at: usize) {
        let mut entry = self.entries.remove(at);
        entry.ts = now_ms();
        self.entries.insert(0, entry);
        self.save();
    }

}

impl Clipboard {
    /// Stores a capture. Returns None for an exact repeat of the newest entry (or when a file cannot be written),
    /// else whether a "not saved" notice was cleared. The files are written outside the store lock.
    fn add(&self, new: Prepared) -> Option<bool> {
        let (id, dir) = {
            let mut store = self.lock();
            if store.promote(new.kind, new.hash) {
                return None;
            }
            store.next_id += 1; // an id burned by a failed write is harmless
            (store.next_id - 1, store.dir.clone())
        };
        let Prepared { kind, text, html, rtf, width, height, thumb, hash, png, preview, source } = new;
        let img = dir.join("img");
        if (png.is_some() || html.is_some() || rtf.is_some()) && fs::create_dir_all(&img).is_err() {
            return None;
        }
        if let Some(bytes) = &png {
            fs::write(rich_path(&dir, id, "png"), bytes).ok()?;
        }
        if let Some(bytes) = &preview {
            let _ = fs::write(rich_path(&dir, id, "preview.png"), bytes); // recreated on demand if this fails
        }
        if let Some(bytes) = &thumb {
            let _ = fs::write(rich_path(&dir, id, "thumb.png"), bytes); // likewise
        }
        let write_rich = |body: &Option<String>, ext: &str| match body {
            Some(body) => fs::write(rich_path(&dir, id, ext), body).is_ok(),
            None => false,
        };
        let (has_html, has_rtf) = (write_rich(&html, "html"), write_rich(&rtf, "rtf"));
        let mut entry = Entry {
            id,
            kind,
            pinned: false,
            ts: now_ms(),
            hash,
            text,
            html: None,
            rtf: None,
            has_html,
            has_rtf,
            width,
            height,
            source,
            preview: String::new(),
            chars: 0,
            lines: 0,
        };
        entry.derive();
        let mut store = self.lock();
        let had_notice = store.last_skip.take().is_some();
        store.entries.insert(0, entry);
        store.trim();
        store.save();
        Some(had_notice)
    }
}

impl Captured {
    fn kind_and_hash(&self) -> (Kind, u64) {
        match self {
            Captured::Text { text, .. } => (Kind::Text, hash_of(text.as_bytes())),
            Captured::Image { rgba, .. } => (Kind::Image, hash_of(rgba)),
            Captured::Files { paths } => (Kind::Files, hash_of(paths.join("\n").as_bytes())),
        }
    }
}

/// Everything expensive about a capture (thumbnail, PNG encoding), done before the store lock is taken so
/// listing or searching the history never waits behind a large image.
#[derive(Default)]
struct Prepared {
    kind: Kind,
    text: Option<String>,
    html: Option<String>,
    rtf: Option<String>,
    width: u32,
    height: u32,
    /// Row thumbnail PNG, written to `img/<id>.thumb.png` (not inline in history.json, which every copy rewrites).
    thumb: Option<Vec<u8>>,
    hash: u64,
    png: Option<Vec<u8>>,
    preview: Option<Vec<u8>>,
    source: Option<Arc<str>>,
}

impl Prepared {
    fn new(captured: Captured, hash: u64, source: Option<Arc<str>>) -> Option<Self> {
        Some(match captured {
            Captured::Text { text, html, rtf } => Prepared { text: Some(text), html, rtf, hash, source, ..Default::default() },
            Captured::Files { paths } => Prepared { kind: Kind::Files, text: Some(paths.join("\n")), hash, source, ..Default::default() },
            Captured::Image { width, height, rgba, png } => Prepared {
                kind: Kind::Image,
                width,
                height,
                thumb: thumbnail(width, height, &rgba),
                hash,
                png: Some(match png { Some(png) => png, None => encode_png(width, height, &rgba)? }),
                preview: { let (w, h, out) = downscale(width, height, &rgba, PREVIEW_EDGE); encode_png(w, h, &out) },
                source,
                ..Default::default()
            },
        })
    }
}

/// PNG through WIC (Windows' own codec). The thread joins an apartment first; failing harmlessly if it has one.
#[cfg(target_os = "windows")]
fn wic<T>(work: impl FnOnce(&windows::Win32::Graphics::Imaging::IWICImagingFactory) -> windows::core::Result<T>) -> Option<T> {
    use windows::Win32::{Graphics::Imaging::{CLSID_WICImagingFactory}, System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx}};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        work(&CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?).ok()
    }
}

/// RGBA8 (straight alpha) as PNG bytes.
pub(crate) fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    #[cfg(target_os = "windows")]
    return wic(|factory| unsafe {
        use windows::Win32::{Graphics::Imaging::*, System::Com::{STREAM_SEEK_END, STREAM_SEEK_SET, StructuredStorage::CreateStreamOnHGlobal}};
        let bitmap = factory.CreateBitmapFromMemory(width, height, &GUID_WICPixelFormat32bppRGBA, width * 4, rgba)?;
        let stream = CreateStreamOnHGlobal(Default::default(), true)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let (mut frame, mut options) = (None, None);
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let frame = frame.ok_or(windows::Win32::Foundation::E_UNEXPECTED)?;
        frame.Initialize(options.as_ref())?;
        frame.WriteSource(&bitmap, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
        let mut len = 0;
        stream.Seek(0, STREAM_SEEK_END, Some(&mut len))?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut out = vec![0u8; len as usize];
        stream.Read(out.as_mut_ptr().cast(), len as u32, None).ok()?;
        Ok(out)
    });
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (width, height, rgba);
        None
    }
}

/// Any PNG (8/16-bit, gray, palette, alpha) as RGBA8 with straight alpha.
fn decode_png(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    #[cfg(target_os = "windows")]
    return wic(|factory| unsafe {
        use windows::Win32::Graphics::Imaging::*;
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let frame = factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?.GetFrame(0)?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        if w == 0 || h == 0 || w as u64 * h as u64 > MAX_IMAGE_PIXELS {
            return Err(windows::Win32::Foundation::E_INVALIDARG.into());
        }
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(&frame, &GUID_WICPixelFormat32bppRGBA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        converter.CopyPixels(std::ptr::null(), w * 4, &mut rgba)?;
        Ok((w, h, rgba))
    })
    .ok_or_else(|| "Unsupported image".to_owned());
    #[cfg(not(target_os = "windows"))]
    {
        let _ = bytes;
        Err("Unsupported image".into())
    }
}

/// RTF is 8-bit text: bytes are kept one char each (Latin-1), so non-ASCII bytes survive the round trip exactly.
fn rtf_from_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}
fn rtf_to_bytes(rtf: &str) -> Vec<u8> {
    rtf.chars().map(|c| u8::try_from(c).unwrap_or(b'?')).collect()
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

/// A CF_HDROP block (DROPFILES header + NUL-separated paths, double-NUL ended) for these paths.
#[cfg(any(target_os = "windows", test))]
fn hdrop_from_paths(paths: &[String]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&20u32.to_le_bytes()); // pFiles: the list starts right after the 20-byte header
    data.extend_from_slice(&[0u8; 12]); // pt, fNC
    data.extend_from_slice(&1u32.to_le_bytes()); // fWide
    for path in paths {
        data.extend(utf16z(path));
    }
    data.extend_from_slice(&[0, 0]);
    data
}

/// The paths in a CF_HDROP block (wide or ANSI).
#[cfg(any(target_os = "windows", test))]
fn paths_from_hdrop(data: &[u8]) -> Vec<String> {
    let at = |i: usize| data.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (Some(start), Some(wide)) = (at(0), at(16)) else { return Vec::new() };
    let Some(list) = data.get(start as usize..) else { return Vec::new() };
    let joined = if wide != 0 {
        String::from_utf16_lossy(&list.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>())
    } else {
        list.iter().map(|&b| b as char).collect()
    };
    joined.split('\0').take_while(|s| !s.is_empty()).map(str::to_owned).collect()
}

/// Box-filtered preview that fits in THUMB_EDGE, as PNG bytes.
fn thumbnail(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let (tw, th, out) = downscale(width, height, rgba, THUMB_EDGE);
    encode_png(tw, th, &out)
}

/// Box-filtered copy that fits in `edge` (never enlarged).
fn downscale(width: u32, height: u32, rgba: &[u8], edge: u32) -> (u32, u32, Vec<u8>) {
    let scale = (edge as f32 / width.max(height) as f32).min(1.0);
    let tw = ((width as f32 * scale).round() as u32).max(1);
    let th = ((height as f32 * scale).round() as u32).max(1);
    let mut out = vec![0u8; (tw * th * 4) as usize];
    for ty in 0..th {
        let (y0, y1) = (ty * height / th, ((ty + 1) * height / th).max(ty * height / th + 1).min(height));
        for tx in 0..tw {
            let (x0, x1) = (tx * width / tw, ((tx + 1) * width / tw).max(tx * width / tw + 1).min(width));
            let (step_x, step_y) = (((x1 - x0) / 6).max(1), ((y1 - y0) / 6).max(1));
            let (mut sum, mut count) = ([0u32; 4], 0u32);
            let mut y = y0;
            while y < y1 {
                let mut x = x0;
                while x < x1 {
                    let at = ((y * width + x) * 4) as usize;
                    for c in 0..4 {
                        sum[c] += rgba[at + c] as u32;
                    }
                    count += 1;
                    x += step_x;
                }
                y += step_y;
            }
            let at = ((ty * tw + tx) * 4) as usize;
            for c in 0..4 {
                out[at + c] = (sum[c] / count.max(1)) as u8;
            }
        }
    }
    (tw, th, out)
}

/// Pixels of a clipboard DIB as RGBA. Only the common 24/32-bit layouts are handled; others are skipped.
fn dib_to_rgba(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let u32_at = |at: usize| data.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let header = u32_at(0)? as usize;
    let width = u32_at(4)? as i32;
    let raw_height = u32_at(8)? as i32;
    let bits = u16::from_le_bytes([*data.get(14)?, *data.get(15)?]);
    let compression = u32_at(16)?;
    let (width, height, top_down) = (width.unsigned_abs(), raw_height.unsigned_abs(), raw_height < 0);
    if header < 40 || width == 0 || height == 0 || !(bits == 24 || bits == 32) || !(compression == 0 || compression == 3) {
        return None;
    }
    if width as u64 * height as u64 > MAX_IMAGE_PIXELS {
        return None;
    }
    // Channel masks: stored in V4/V5 headers, or right after a 40-byte header for BI_BITFIELDS.
    let mut masks = [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000]; // R, G, B, A of a BGRA pixel
    let mut offset = header;
    if compression == 3 {
        if header >= 56 {
            masks = [u32_at(40)?, u32_at(44)?, u32_at(48)?, u32_at(52)?];
        } else {
            masks = [u32_at(40)?, u32_at(44)?, u32_at(48)?, 0];
            offset += 12;
        }
    }
    let stride = (width as usize * bits as usize).div_ceil(32) * 4;
    let pixels = data.get(offset..)?;
    if pixels.len() < stride * (height as usize - 1) + width as usize * (bits as usize / 8) {
        return None;
    }
    let shift = |mask: u32| if mask == 0 { 0 } else { mask.trailing_zeros() };
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    let mut any_alpha = false;
    for row in 0..height as usize {
        let source_row = if top_down { row } else { height as usize - 1 - row };
        let line = &pixels[source_row * stride..];
        for col in 0..width as usize {
            let out = (row * width as usize + col) * 4;
            if bits == 24 {
                rgba[out..out + 3].copy_from_slice(&[line[col * 3 + 2], line[col * 3 + 1], line[col * 3]]);
                rgba[out + 3] = 255;
            } else {
                let value = u32::from_le_bytes([line[col * 4], line[col * 4 + 1], line[col * 4 + 2], line[col * 4 + 3]]);
                rgba[out] = ((value & masks[0]) >> shift(masks[0])) as u8;
                rgba[out + 1] = ((value & masks[1]) >> shift(masks[1])) as u8;
                rgba[out + 2] = ((value & masks[2]) >> shift(masks[2])) as u8;
                let alpha = if masks[3] != 0 { ((value & masks[3]) >> shift(masks[3])) as u8 } else { line[col * 4 + 3] };
                any_alpha |= alpha != 0;
                rgba[out + 3] = alpha;
            }
        }
    }
    // A 32-bit BI_RGB bitmap often leaves alpha at 0 meaning "opaque".
    if bits == 32 && !any_alpha {
        rgba.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    }
    Some((width, height, rgba))
}

fn view_of(entry: &Entry) -> View {
    View {
        id: entry.id,
        kind: entry.kind,
        preview: entry.preview.clone(),
        chars: entry.chars,
        lines: entry.lines,
        pinned: entry.pinned,
        ts: entry.ts,
        width: entry.width,
        height: entry.height,
        rich: entry.has_html || entry.has_rtf,
        source: entry.source.clone(),
        path: if entry.kind == Kind::Files { entry.text.as_deref().and_then(|t| t.lines().next()).map(Arc::from) } else { None },
    }
}

/// Case-insensitive substring test over lowercase needle chars, without lowercasing (allocating) the haystack.
fn contains_ci(haystack: &str, needle: &[char]) -> bool {
    needle.is_empty()
        || haystack.char_indices().any(|(at, c)| c.to_lowercase().next() == Some(needle[0]) && haystack[at..].chars().flat_map(char::to_lowercase).take(needle.len()).eq(needle.iter().copied()))
}

impl Clipboard {
    /// Pinned first, then newest; `query` filters text (and "image"/"screenshot"/"picture" match images).
    pub fn list(&self, query: &str) -> Vec<View> {
        let store = self.lock();
        let needle = query.trim().to_lowercase();
        let chars: Vec<char> = needle.chars().collect();
        let matches = |entry: &Entry| {
            needle.is_empty()
                || match entry.kind {
                    Kind::Text | Kind::Files => entry.text.as_deref().is_some_and(|t| contains_ci(t, &chars)),
                    Kind::Image => "image".contains(&needle) || "screenshot".contains(&needle) || "picture".contains(&needle),
                }
        };
        let pinned = store.entries.iter().filter(|e| e.pinned && matches(e));
        let rest = store.entries.iter().filter(|e| !e.pinned && matches(e));
        pinned.chain(rest).map(view_of).collect()
    }

    /// The newest `n` entries, newest first (pinned or not).
    pub fn recent(&self, n: usize) -> Vec<View> {
        self.lock().entries.iter().take(n).map(view_of).collect()
    }

    pub fn settings(&self) -> Settings {
        self.lock().settings()
    }

    pub fn pin(&self, id: u64, pinned: bool) {
        let mut store = self.lock();
        if let Some(entry) = store.entries.iter_mut().find(|e| e.id == id) {
            entry.pinned = pinned;
        }
        store.trim(); // unpinning can push an old entry over the limit
        store.save();
        drop(store);
        notify(Notice::Changed);
    }

    pub fn delete(&self, id: u64) {
        let mut store = self.lock();
        if let Some(at) = store.entries.iter().position(|e| e.id == id) {
            let removed = store.entries.remove(at);
            store.drop_files(&removed);
            store.save();
        }
        drop(store);
        notify(Notice::Changed);
    }

    pub fn clear(&self) {
        let mut store = self.lock();
        store.entries.clear();
        let _ = fs::remove_dir_all(store.dir.join("img"));
        store.save();
        drop(store);
        notify(Notice::Changed);
    }

    pub fn set_paused(&self, paused: bool) {
        let mut store = self.lock();
        store.paused = paused;
        store.save();
        drop(store);
        notify(Notice::Settings);
        #[cfg(target_os = "windows")]
        win::set_listening(!paused);
    }

    pub fn set_skip_private(&self, skip: bool) {
        let mut store = self.lock();
        store.skip_private = skip;
        store.save();
        drop(store);
        notify(Notice::Settings);
    }

    /// The hover preview of an image entry (at most PREVIEW_EDGE), made from the full image on first use.
    pub fn preview_rgba(id: u64) -> Option<(u32, u32, Vec<u8>)> {
        let dir = DIR.get()?;
        let path = rich_path(dir, id, "preview.png");
        if let Ok(bytes) = fs::read(&path) {
            return decode_png(&bytes).ok();
        }
        let (w, h, rgba) = decode_png(&fs::read(rich_path(dir, id, "png")).ok()?).ok()?;
        let (pw, ph, out) = downscale(w, h, &rgba, PREVIEW_EDGE);
        if let Some(bytes) = encode_png(pw, ph, &out) {
            let _ = fs::write(&path, bytes);
        }
        Some((pw, ph, out))
    }

    pub fn set_limit(&self, limit: usize) -> Result<(), String> {
        if !LIMITS.contains(&limit) {
            return Err("Unsupported history size".into());
        }
        let mut store = self.lock();
        store.limit = limit;
        store.trim();
        store.save();
        drop(store);
        notify(Notice::Settings);
        notify(Notice::Changed);
        Ok(())
    }

    pub fn dismiss_skip(&self) {
        self.lock().last_skip = None;
        notify(Notice::Settings);
    }

    /// Puts an entry back on the Windows clipboard (without re-capturing it) and returns focus to the
    /// app that was active before the island was used, so Ctrl+V pastes straight away.
    pub fn copy(&self, id: u64) -> Result<(), String> {
        let (kind, text, rich, dir, png) = {
            let store = self.lock();
            let entry = store.entries.iter().find(|e| e.id == id).ok_or("That entry no longer exists")?;
            let png = if entry.kind == Kind::Image { Some(fs::read(store.image_path(id)).map_err(|_| "The image file is missing")?) } else { None };
            (entry.kind, entry.text.clone(), (entry.has_html, entry.has_rtf), store.dir.clone(), png)
        };
        // Using an entry makes it the newest.
        {
            let mut store = self.lock();
            if let Some(at) = store.entries.iter().position(|e| e.id == id).filter(|&at| at > 0) {
                store.promote_at(at);
                drop(store);
                notify(Notice::Changed);
            }
        }
        let (html, rtf) = read_rich(&dir, id, rich);
        #[cfg(target_os = "windows")]
        {
            win::write_entry(kind, text.as_deref(), html.as_deref(), rtf.as_deref(), png)?;
            win::restore_foreground();
            Ok(())
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (kind, text, html, rtf, png);
            Err("Clipboard access is Windows-only".into())
        }
    }

    /// What dragging an entry out offers: its clipboard formats, and the files it stands for (copied files that still
    /// exist, or a saved image's PNG) so the shell drags them as files too. An image is its PNG file alone: with its
    /// pixels added as well, browsers count two images (Google's image search refuses that). Nothing changes in the
    /// history.
    #[cfg(target_os = "windows")]
    pub fn drag_payload(&self, id: u64) -> Result<(Vec<(u32, Vec<u8>)>, Vec<PathBuf>), String> {
        let (kind, text, rich, dir, image) = {
            let store = self.lock();
            let entry = store.entries.iter().find(|e| e.id == id).ok_or("That entry no longer exists")?;
            (entry.kind, entry.text.clone(), (entry.has_html, entry.has_rtf), store.dir.clone(), store.image_path(id))
        };
        if kind == Kind::Image {
            return if image.exists() { Ok((Vec::new(), vec![image])) } else { Err("The image file is missing".into()) };
        }
        let (html, rtf) = read_rich(&dir, id, rich);
        let files = match kind {
            Kind::Files => text.as_deref().unwrap_or("").lines().map(PathBuf::from).filter(|p| p.exists()).collect(),
            Kind::Image => vec![image],
            Kind::Text => Vec::new(),
        };
        if kind == Kind::Files && files.is_empty() {
            return Err("The files are gone".into());
        }
        Ok((win::entry_formats(kind, text.as_deref(), html.as_deref(), rtf.as_deref(), None)?, files))
    }

    /// Puts new text on the Windows clipboard (marked as our own write, so the listener leaves it alone) and stores it
    /// once in the history, unless monitoring is paused. Focus stays where it is.
    pub fn copy_text(&self, text: &str) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            win::write_entry(Kind::Text, Some(text), None, None, None)?;
            self.remember(text);
            Ok(())
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = text;
            Err("Clipboard access is Windows-only".into())
        }
    }

    #[cfg(any(target_os = "windows", test))]
    fn remember(&self, text: &str) {
        if !self.lock().paused {
            self.record(Captured::Text { text: text.to_owned(), html: None, rtf: None }, None);
        }
    }

    /// Stores a capture and says so; a copy already in the history moves to the top instead.
    #[cfg(any(target_os = "windows", test))]
    fn record(&self, captured: Captured, source: Option<Arc<str>>) {
        let (kind, hash) = captured.kind_and_hash();
        if self.lock().promote(kind, hash) {
            notify(Notice::Changed);
            return;
        }
        // Thumbnail and PNG encoding happen here, outside the store lock.
        if let Some(prepared) = Prepared::new(captured, hash, source)
            && let Some(had_notice) = self.add(prepared)
        {
            notify(Notice::Changed);
            if had_notice {
                notify(Notice::Settings); // clears the "not saved" notice
            }
        }
    }

    /// Writes history.json now, on the calling thread (on exit: the background writer may still hold the last change).
    pub fn flush(&self) {
        let store = self.lock();
        if let Some((bytes, sequence)) = store.serialized() {
            write_history(&store.dir, &bytes, sequence);
        }
    }

    /// The row thumbnail as RGBA from `img/<id>.thumb.png`; made from the preview (or the image) when missing,
    /// which also covers history files that kept thumbnails inline.
    pub fn thumb_rgba(id: u64) -> Option<(u32, u32, Vec<u8>)> {
        let dir = DIR.get()?;
        let path = rich_path(dir, id, "thumb.png");
        if let Some(thumb) = fs::read(&path).ok().and_then(|bytes| decode_png(&bytes).ok()) {
            return Some(thumb);
        }
        // Old entries: from the preview, or from the image itself when it is small (a huge one would stall the panel).
        let bytes = fs::read(rich_path(dir, id, "preview.png"))
            .ok()
            .or_else(|| fs::read(rich_path(dir, id, "png")).ok().filter(|b| b.len() <= 4 << 20))?;
        let (w, h, rgba) = decode_png(&bytes).ok()?;
        let (tw, th, out) = downscale(w, h, &rgba, THUMB_EDGE);
        if let Some(png) = encode_png(tw, th, &out) {
            let _ = fs::write(&path, png);
        }
        Some((tw, th, out))
    }
}

/// Starts the clipboard listener: `on_notice` hears every change.
pub fn start_with(clip: Clipboard, on_notice: impl Fn(Notice) + Send + Sync + 'static) {
    let _ = NOTIFY.set(Box::new(on_notice));
    #[cfg(target_os = "windows")]
    win::start(clip);
    #[cfg(not(target_os = "windows"))]
    let _ = clip;
}
/// CF_DIB, shared with the screenshot module.
#[cfg(target_os = "windows")]
pub(crate) const CF_DIB: u32 = 8;

/// The window `note_foreground` last saw (0 = none), for the Lens helper to hand focus back to.
#[cfg(target_os = "windows")]
pub fn noted_foreground() -> isize {
    win::noted_foreground()
}

/// Hands focus back to the app that was active before the island was used.
#[cfg(target_os = "windows")]
pub fn restore_foreground() {
    win::restore_foreground();
}

/// Called from the overlay thread so we know which app to hand focus back to.
#[cfg(target_os = "windows")]
pub fn note_foreground() {
    win::note_foreground();
}

// ---------------------------------------------------------------- Windows

#[cfg(target_os = "windows")]
mod win {
    use super::*;
    use std::{ffi::c_void, sync::OnceLock, time::Duration};
    use windows::{
        Win32::{
            Foundation::{GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
            System::{
                DataExchange::{
                    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
                    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, RemoveClipboardFormatListener,
                    SetClipboardData,
                },
                LibraryLoader::GetModuleHandleW,
                Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            },
            UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DispatchMessageW, GetForegroundWindow, GetMessageW, KillTimer, SetTimer,
                GetWindowThreadProcessId, HWND_MESSAGE, IsWindow, MSG, PostMessageW, RegisterClassW,
                SetForegroundWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLIPBOARDUPDATE, WM_TIMER, WNDCLASSW,
            },
        },
        core::{PCWSTR, w},
    };

    use super::CF_DIB;
    const CF_UNICODETEXT: u32 = 13;
    const CF_DIBV5: u32 = 17;
    const CF_HDROP: u32 = 15;

    static CLIP: OnceLock<Clipboard> = OnceLock::new();
    static LISTENER: AtomicIsize = AtomicIsize::new(0);
    static OUR_WRITE: AtomicU32 = AtomicU32::new(0); // clipboard sequence number after our own write
    static LAST_FOREGROUND: AtomicIsize = AtomicIsize::new(0);

    const TIMER_ID: usize = 1;
    const MAX_ATTEMPTS: u32 = 30; // ~2 seconds of patience for a slow copying app
    static ATTEMPTS: AtomicU32 = AtomicU32::new(0);
    static LAST_SEQUENCE: AtomicU32 = AtomicU32::new(0);

    fn format(name: PCWSTR) -> u32 {
        unsafe { RegisterClipboardFormatW(name) }
    }

    fn listener() -> HWND {
        HWND(LISTENER.load(Ordering::Relaxed) as *mut c_void)
    }

    /// Blocking open with a short retry, used only when we write to the clipboard.
    fn open() -> bool {
        for _ in 0..12 {
            if unsafe { OpenClipboard(Some(listener())) }.is_ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        false
    }

    fn available(format: u32) -> bool {
        unsafe { IsClipboardFormatAvailable(format) }.is_ok()
    }

    /// Raw bytes of a global-memory clipboard format. Must be called with the clipboard open.
    fn bytes(format: u32) -> Option<Vec<u8>> {
        unsafe {
            let handle = GetClipboardData(format).ok()?;
            let memory = HGLOBAL(handle.0);
            let size = GlobalSize(memory);
            let pointer = GlobalLock(memory) as *const u8;
            if pointer.is_null() {
                return None;
            }
            let copy = std::slice::from_raw_parts(pointer, size).to_vec();
            let _ = GlobalUnlock(memory);
            Some(copy)
        }
    }

    fn until_nul(mut data: Vec<u8>) -> Vec<u8> {
        if let Some(end) = data.iter().position(|&b| b == 0) {
            data.truncate(end);
        }
        data
    }

    /// Bytes copied off the clipboard while it was open; all parsing happens after it is released.
    #[derive(Default)]
    struct RawData {
        text: Option<Vec<u8>>,
        html: Option<Vec<u8>>,
        rtf: Option<Vec<u8>>,
        dib: Option<Vec<u8>>,
        png: Option<Vec<u8>>,
        files: Option<Vec<u8>>,
    }

    enum Read {
        /// Nothing we store. The reason is set when the user should be told (private, unsupported).
        Skip(Option<&'static str>),
        /// The data is not ready yet (the owner is still rendering it); try again shortly.
        Retry,
        Got(RawData),
    }

    /// Copies the bytes we care about as fast as possible so other apps are never kept waiting.
    /// The source app asked monitors not to keep this copy (password managers, private browser windows).
    fn marked_private() -> bool {
        if available(format(w!("ExcludeClipboardContentFromMonitorProcessing"))) || available(format(w!("Clipboard Viewer Ignore"))) {
            return true;
        }
        let history = format(w!("CanIncludeInClipboardHistory"));
        available(history) && bytes(history).is_some_and(|b| b.len() >= 4 && b[..4] == [0, 0, 0, 0])
    }

    fn read_raw(skip_private: bool) -> Read {
        if skip_private && marked_private() {
            return Read::Skip(Some("private"));
        }
        let (html_format, rtf_format, png_format) = (format(w!("HTML Format")), format(w!("Rich Text Format")), format(w!("PNG")));
        let mut raw = RawData::default();
        if available(CF_UNICODETEXT) {
            match bytes(CF_UNICODETEXT) {
                Some(text) => raw.text = Some(text),
                None => return Read::Retry,
            }
            // Rich bodies bigger than we keep would be thrown away anyway; not asking for them spares the copying
            // app (e.g. a large Excel range) from rendering them while the clipboard is held open.
            if raw.text.as_ref().is_some_and(|t| t.len() / 2 <= MAX_RICH_BYTES) {
                raw.html = if available(html_format) { bytes(html_format) } else { None };
                raw.rtf = if available(rtf_format) { bytes(rtf_format) } else { None };
            }
        } else if available(CF_HDROP) {
            match bytes(CF_HDROP) {
                Some(files) => raw.files = Some(files),
                None => return Read::Retry,
            }
        } else if available(png_format) || available(CF_DIBV5) || available(CF_DIB) {
            // PNG keeps transparency; the DIB (the only image many apps offer) is read only without it (see `read_dib`).
            raw.png = bytes(png_format);
            if raw.png.is_none() {
                raw.dib = bytes(CF_DIBV5).or_else(|| bytes(CF_DIB));
                if raw.dib.is_none() {
                    return Read::Retry;
                }
            }
        } else if available(html_format) {
            match bytes(html_format) {
                Some(html) => raw.html = Some(html),
                None => return Read::Retry,
            }
        } else {
            // Custom app formats are not stored.
            let empty = unsafe { windows::Win32::System::DataExchange::EnumClipboardFormats(0) } == 0;
            return Read::Skip(if empty { None } else { Some("unsupported") });
        }
        Read::Got(raw)
    }

    /// Err carries why nothing was stored ("" = nothing worth mentioning).
    fn parse(raw: RawData) -> Result<Captured, &'static str> {
        let body = |data: Option<Vec<u8>>| data.map(until_nul).filter(|d| !d.is_empty() && d.len() <= MAX_RICH_BYTES);
        let rich = |data: Option<Vec<u8>>| body(data).map(|d| String::from_utf8_lossy(&d).into_owned());
        let rtf = body(raw.rtf).map(|d| super::rtf_from_bytes(&d));
        if let Some(raw_text) = raw.text {
            let units: Vec<u16> = raw_text.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
            let text = String::from_utf16_lossy(&units);
            if text.trim().is_empty() {
                return Err("");
            }
            if text.chars().count() > MAX_TEXT_CHARS {
                return Err("too-large");
            }
            return Ok(Captured::Text { text, html: rich(raw.html), rtf });
        }
        if let Some(files) = raw.files {
            let paths = super::paths_from_hdrop(&files);
            return if paths.is_empty() { Err("") } else { Ok(Captured::Files { paths }) };
        }
        if raw.png.is_some() || raw.dib.is_some() {
            let pixels = (raw.png.as_deref().and_then(|p| super::decode_png(p).ok()).zip(raw.png))
                .map(|((width, height, rgba), png)| (width, height, rgba, Some(png)))
                .or_else(|| raw.dib.as_deref().and_then(dib_to_rgba).map(|(width, height, rgba)| (width, height, rgba, None)));
            let Some((width, height, rgba, png)) = pixels else { return Err("unsupported") };
            return Ok(Captured::Image { width, height, rgba, png });
        }
        // HTML without a plain-text companion: keep a readable text version.
        let html = String::from_utf8_lossy(&until_nul(raw.html.ok_or("")?)).into_owned();
        let text = strip_tags(&html);
        if text.trim().is_empty() {
            return Err("");
        }
        Ok(Captured::Text { text, html: Some(html).filter(|h| h.len() <= MAX_RICH_BYTES), rtf: None })
    }

    /// Cheap tag stripper for the rare HTML-only clipboard.
    fn strip_tags(html: &str) -> String {
        let body = html.split("<!--StartFragment-->").nth(1).and_then(|s| s.split("<!--EndFragment-->").next()).unwrap_or(html);
        let mut out = String::new();
        let mut in_tag = false;
        for c in body.chars() {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => out.push(c),
                _ => {}
            }
        }
        out.replace("&nbsp;", " ").replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"")
    }

    /// The product name of the app owning `window` ("Google Chrome", "Microsoft Word"), else its file name. Cached
    /// per executable; this runs on the clipboard thread only.
    fn source_app(window: HWND) -> Option<Arc<str>> {
        use windows::Win32::{Foundation::CloseHandle, Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
            System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW}};
        thread_local! { static NAMES: std::cell::RefCell<std::collections::HashMap<String, Arc<str>>> = Default::default(); }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        let path = unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 520];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
            let _ = CloseHandle(process);
            if !ok { return None; }
            String::from_utf16_lossy(&buf[..len as usize])
        };
        if let Some(name) = NAMES.with(|n| n.borrow().get(&path).cloned()) {
            return Some(name);
        }
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let description = unsafe {
            let size = GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None);
            let mut info = vec![0u8; size as usize];
            (size > 0 && GetFileVersionInfoW(PCWSTR(wide.as_ptr()), None, size, info.as_mut_ptr() as *mut _).is_ok()).then(|| {
                let query = |q: &str| -> Option<(*const u8, u32)> {
                    let q: Vec<u16> = q.encode_utf16().chain(std::iter::once(0)).collect();
                    let (mut p, mut n) = (std::ptr::null_mut(), 0u32);
                    VerQueryValueW(info.as_ptr() as *const _, PCWSTR(q.as_ptr()), &mut p, &mut n).as_bool().then_some((p as *const u8, n))
                };
                let (p, _) = query("\\VarFileInfo\\Translation").filter(|(_, n)| *n >= 4)?;
                let (lang, page) = (u16::from_le_bytes([*p, *p.add(1)]), u16::from_le_bytes([*p.add(2), *p.add(3)]));
                let (p, n) = query(&format!("\\StringFileInfo\\{lang:04x}{page:04x}\\FileDescription")).filter(|(_, n)| *n > 1)?;
                let units = std::slice::from_raw_parts(p as *const u16, n as usize);
                Some(String::from_utf16_lossy(units).trim_end_matches('\0').trim().to_owned()).filter(|s| !s.is_empty())
            }).flatten()
        };
        let stem = || std::path::Path::new(&path).file_stem().and_then(|s| s.to_str()).map(str::to_owned);
        let name: Arc<str> = Arc::from(description.or_else(stem)?);
        NAMES.with(|n| n.borrow_mut().insert(path, name.clone()));
        Some(name)
    }

    /// The image as a DIB, if the clipboard has not changed since `sequence`.
    fn read_dib(sequence: u32) -> Option<Vec<u8>> {
        unsafe { OpenClipboard(Some(listener())) }.ok()?;
        let dib = (unsafe { GetClipboardSequenceNumber() } == sequence).then(|| bytes(CF_DIBV5).or_else(|| bytes(CF_DIB))).flatten();
        let _ = unsafe { CloseClipboard() };
        dib
    }

    fn note_skip(clip: &Clipboard, reason: &'static str) {
        clip.lock().last_skip = Some(SkipInfo { reason, ts: now_ms() });
        notify(Notice::Settings);
    }

    fn schedule(hwnd: HWND, milliseconds: u32) {
        unsafe { SetTimer(Some(hwnd), TIMER_ID, milliseconds, None) };
    }

    /// Windows announces a change as soon as the copying app starts writing, often while it still holds the
    /// clipboard. So a notification only (re)starts a short timer; the read happens when it fires, and if the
    /// clipboard is still busy the read is retried instead of being lost.
    fn on_update(hwnd: HWND) {
        ATTEMPTS.store(0, Ordering::Relaxed);
        schedule(hwnd, 40);
    }

    fn retry(hwnd: HWND) {
        if ATTEMPTS.fetch_add(1, Ordering::Relaxed) < MAX_ATTEMPTS {
            schedule(hwnd, 60);
        }
    }

    fn on_timer(hwnd: HWND) {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_ID);
        }
        let Some(state) = CLIP.get() else { return };
        if state.lock().paused {
            return; // never read the clipboard while paused
        }
        let sequence = unsafe { GetClipboardSequenceNumber() };
        // Skip our own write, and a change we have already handled.
        if sequence == OUR_WRITE.load(Ordering::Relaxed) || sequence == LAST_SEQUENCE.load(Ordering::Relaxed) {
            return;
        }
        let skip_private = state.lock().skip_private;
        if unsafe { OpenClipboard(Some(hwnd)) }.is_err() {
            return retry(hwnd);
        }
        let owner = unsafe { windows::Win32::System::DataExchange::GetClipboardOwner() }.ok().filter(|w| !w.is_invalid());
        let read = read_raw(skip_private);
        let _ = unsafe { CloseClipboard() };
        match read {
            Read::Retry => retry(hwnd),
            Read::Skip(reason) => {
                LAST_SEQUENCE.store(sequence, Ordering::Relaxed);
                if let Some(reason) = reason {
                    note_skip(state, reason);
                }
            }
            Read::Got(raw) => {
                LAST_SEQUENCE.store(sequence, Ordering::Relaxed);
                let had_png = raw.png.is_some();
                let mut parsed = parse(raw);
                // A PNG that does not decode: the DIB was not read, so fetch it now (if the clipboard is still the same).
                if had_png && parsed.is_err() && let Some(dib) = read_dib(sequence) {
                    parsed = parse(RawData { dib: Some(dib), ..Default::default() });
                }
                match parsed {
                    Ok(captured) => state.record(captured, source_app(owner.unwrap_or_else(|| unsafe { GetForegroundWindow() }))),
                    Err("") => {}
                    Err(reason) => note_skip(state, reason),
                }
            }
        }
    }

    unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match message {
            WM_CLIPBOARDUPDATE => {
                on_update(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_ID => {
                on_timer(hwnd);
                LRESULT(0)
            }
            WM_APP => {
                unsafe {
                    if wparam.0 == 1 {
                        let _ = AddClipboardFormatListener(hwnd);
                    } else {
                        let _ = RemoveClipboardFormatListener(hwnd);
                        let _ = KillTimer(Some(hwnd), TIMER_ID);
                    }
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    }

    pub fn start(clip: Clipboard) {
        let _ = CLIP.set(clip.clone());
        let _ = std::thread::Builder::new().name("pebl-clipboard".to_owned()).spawn(move || unsafe {
            let Ok(module) = GetModuleHandleW(None) else { return };
            let instance = HINSTANCE(module.0);
            let class = w!("PeblClipboard");
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(window_proc), hInstance: instance, lpszClassName: class, ..Default::default() });
            let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(instance),
                None,
            ) else {
                return;
            };
            LISTENER.store(hwnd.0 as isize, Ordering::Relaxed);
            if !clip.lock().paused {
                let _ = AddClipboardFormatListener(hwnd);
            }
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        });
    }

    /// Subscribes or unsubscribes from change notifications (handled on the listener's own thread).
    pub fn set_listening(on: bool) {
        let raw = LISTENER.load(Ordering::Relaxed);
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut c_void)), WM_APP, WPARAM(on as usize), LPARAM(0));
            }
        }
    }

    /// Hands `data` to the open clipboard as `format`. The clipboard owns the memory on success; on any
    /// failure it is freed here.
    pub fn put(format: u32, data: &[u8]) -> Result<(), String> {
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, data.len()).map_err(|e| e.to_string())?;
            let target = GlobalLock(memory) as *mut u8;
            if target.is_null() {
                let _ = GlobalFree(Some(memory));
                return Err("Could not allocate clipboard memory".into());
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), target, data.len());
            let _ = GlobalUnlock(memory);
            if let Err(error) = SetClipboardData(format, Some(HANDLE(memory.0))) {
                let _ = GlobalFree(Some(memory));
                return Err(error.to_string());
            }
        }
        Ok(())
    }

    /// Every format an entry is offered in, as the clipboard and a drag both hand it out.
    pub fn entry_formats(kind: Kind, text: Option<&str>, html: Option<&str>, rtf: Option<&str>, png: Option<Vec<u8>>) -> Result<Vec<(u32, Vec<u8>)>, String> {
        let mut out = Vec::new();
        match kind {
            Kind::Text => {
                let text = text.unwrap_or("");
                out.push((CF_UNICODETEXT, super::utf16z(text)));
                if let Some(html) = html {
                    out.push((format(w!("HTML Format")), [html.as_bytes(), &[0]].concat()));
                }
                if let Some(rtf) = rtf {
                    out.push((format(w!("Rich Text Format")), [super::rtf_to_bytes(rtf).as_slice(), &[0]].concat()));
                }
            }
            Kind::Files => {
                let paths: Vec<String> = text.unwrap_or("").lines().map(str::to_owned).collect();
                out.push((CF_HDROP, super::hdrop_from_paths(&paths)));
                // DROPEFFECT_COPY: pasting copies the files (never moves them).
                out.push((format(w!("Preferred DropEffect")), 1u32.to_le_bytes().to_vec()));
            }
            Kind::Image => {
                let png = png.ok_or("The image file is missing")?;
                let (width, height, rgba) = decode_png(&png)?;
                // Bottom-up 32-bit BGRA DIB for classic apps, plus PNG for apps that keep transparency.
                let mut dib = Vec::with_capacity(40 + rgba.len());
                dib.extend_from_slice(&40u32.to_le_bytes());
                dib.extend_from_slice(&(width as i32).to_le_bytes());
                dib.extend_from_slice(&(height as i32).to_le_bytes());
                dib.extend_from_slice(&1u16.to_le_bytes());
                dib.extend_from_slice(&32u16.to_le_bytes());
                dib.extend_from_slice(&[0u8; 24]);
                // Classic apps ignore DIB alpha, so transparent pixels are flattened onto white (the PNG keeps them).
                let over_white = |c: u8, a: u8| ((c as u32 * a as u32 + 255 * (255 - a as u32)) / 255) as u8;
                for row in (0..height as usize).rev() {
                    for pixel in rgba[row * width as usize * 4..(row + 1) * width as usize * 4].chunks_exact(4) {
                        let a = pixel[3];
                        dib.extend_from_slice(&[over_white(pixel[2], a), over_white(pixel[1], a), over_white(pixel[0], a), 255]);
                    }
                }
                out.push((CF_DIB, dib));
                out.push((format(w!("PNG")), png));
            }
        }
        Ok(out)
    }

    pub fn write_entry(kind: Kind, text: Option<&str>, html: Option<&str>, rtf: Option<&str>, png: Option<Vec<u8>>) -> Result<(), String> {
        let formats = entry_formats(kind, text, html, rtf, png)?;
        if !open() {
            return Err("The clipboard is busy".into());
        }
        let result = (|| {
            unsafe { EmptyClipboard() }.map_err(|e| e.to_string())?;
            for (format, data) in &formats {
                put(*format, data)?;
            }
            Ok(())
        })();
        let _ = unsafe { CloseClipboard() };
        // The number still moves on close (measured +3 for text), so it is read after, like hold_dib.
        OUR_WRITE.store(unsafe { GetClipboardSequenceNumber() }, Ordering::Relaxed);
        result
    }

    pub fn noted_foreground() -> isize {
        LAST_FOREGROUND.load(Ordering::Relaxed)
    }

    /// Raw clipboard access for the end-to-end test.
    #[cfg(test)]
    pub mod test_io {
        use super::*;
        pub const CF_UNICODETEXT: u32 = super::CF_UNICODETEXT;
        pub fn id(name: &str) -> u32 {
            unsafe { RegisterClipboardFormatW(&windows::core::HSTRING::from(name)) }
        }
        pub fn set(items: &[(u32, Vec<u8>)]) {
            assert!(open(), "clipboard busy");
            unsafe { EmptyClipboard() }.unwrap();
            for (format, data) in items {
                put(*format, data).unwrap();
            }
            let _ = unsafe { CloseClipboard() };
        }
        pub fn read(format: u32) -> Option<Vec<u8>> {
            if !open() {
                return None;
            }
            let data = if available(format) { bytes(format) } else { None };
            let _ = unsafe { CloseClipboard() };
            data
        }
        pub(crate) use crate::clipboard::utf16z;
        pub fn text() -> Option<String> {
            read(CF_UNICODETEXT).map(|b| String::from_utf16_lossy(&b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect::<Vec<_>>()))
        }
    }

    pub fn note_foreground() {
        unsafe {
            let foreground = GetForegroundWindow();
            if foreground.0.is_null() {
                return;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(foreground, Some(&mut pid));
            if pid != std::process::id() {
                LAST_FOREGROUND.store(foreground.0 as isize, Ordering::Relaxed);
            }
        }
    }

    pub fn restore_foreground() {
        let raw = LAST_FOREGROUND.load(Ordering::Relaxed);
        if raw != 0 {
            let window = HWND(raw as *mut c_void);
            unsafe {
                if IsWindow(Some(window)).as_bool() {
                    let _ = SetForegroundWindow(window);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// End to end on the real Windows clipboard: rich text, files, a PNG-only transparent image, a repeat and a
    /// private copy go through the live listener, then come back out of the history intact. The user's clipboard
    /// text is put back afterwards. Run: cargo test --release --lib -- --ignored --exact clipboard::tests::clipboard_round_trip_sweep
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore]
    fn clipboard_round_trip_sweep() {
        use win::test_io::*;
        struct Restore(Option<String>);
        impl Drop for Restore {
            fn drop(&mut self) {
                if let Some(text) = self.0.take() {
                    set(&[(CF_UNICODETEXT, utf16z(&text))]);
                }
            }
        }
        let _restore = Restore(text());
        let dir = std::env::temp_dir().join(format!("pebl-clip-sweep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let clip = Clipboard::load(dir.clone());
        start_with(clip.clone(), |_| {});
        std::thread::sleep(std::time::Duration::from_millis(300));
        let wait_for = |count: usize| {
            for _ in 0..80 {
                if clip.list("").len() >= count {
                    return clip.list("").remove(0);
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            panic!("capture {count} never arrived");
        };
        let trim = |mut b: Vec<u8>| { while b.last() == Some(&0) { b.pop(); } b };

        // Rich text with a non-ASCII RTF byte survives byte for byte.
        let rtf = b"{\\rtf1\\ansi caf\xe9}".to_vec();
        set(&[(CF_UNICODETEXT, utf16z("caf\u{e9} PEBL-TEST")), (id("Rich Text Format"), [rtf.as_slice(), &[0]].concat())]);
        let entry = wait_for(1);
        assert!(entry.kind == Kind::Text && entry.rich, "rich text not captured: {entry:?}");
        clip.copy(entry.id).unwrap();
        assert_eq!(trim(read(id("Rich Text Format")).unwrap()), rtf, "RTF bytes changed");

        // Copied files come back as a file list that pastes as a copy.
        let paths = vec!["C:\\PEBL-TEST\\a.txt".to_owned(), "C:\\PEBL-TEST\\b c\\d.png".to_owned()];
        set(&[(15, hdrop_from_paths(&paths))]);
        let entry = wait_for(2);
        assert!(entry.kind == Kind::Files && entry.lines == 2, "files not captured: {entry:?}");
        clip.copy(entry.id).unwrap();
        assert_eq!(paths_from_hdrop(&read(15).unwrap()), paths);
        assert_eq!(read(id("Preferred DropEffect")).unwrap()[..4], [1, 0, 0, 0]);

        // A PNG-only image with a transparent pixel: kept with alpha, flattened onto white in the DIB copy.
        let rgba = [255, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 255, 255, 255, 255, 255];
        set(&[(id("PNG"), encode_png(2, 2, &rgba).unwrap())]);
        let entry = wait_for(3);
        assert!(entry.kind == Kind::Image && (entry.width, entry.height) == (2, 2), "PNG not captured: {entry:?}");
        assert!(Clipboard::preview_rgba(entry.id).is_some(), "no hover preview");
        clip.copy(entry.id).unwrap();
        assert_eq!(decode_png(&read(id("PNG")).unwrap()).unwrap().2, rgba);
        let dib = read(8).unwrap();
        // Bottom-up rows: the top row (red, transparent) is the second row of pixel data.
        assert_eq!(&dib[40 + 8 + 4..40 + 8 + 8], &[255, 255, 255, 255], "transparent pixel not flattened to white");

        // A repeat moves the old entry to the top instead of adding one.
        set(&[(CF_UNICODETEXT, utf16z("caf\u{e9} PEBL-TEST"))]);
        std::thread::sleep(std::time::Duration::from_millis(600));
        let list = clip.list("");
        assert_eq!((list.len(), list[0].kind), (3, Kind::Text), "repeat was stored twice or not promoted");

        // With "skip private copies" on, a copy marked private is not stored.
        clip.set_skip_private(true);
        set(&[(CF_UNICODETEXT, utf16z("PEBL-TEST secret")), (id("ExcludeClipboardContentFromMonitorProcessing"), vec![0])]);
        std::thread::sleep(std::time::Duration::from_millis(600));
        assert_eq!(clip.list("").len(), 3, "private copy was stored");
        assert_eq!(clip.settings().last_skip.map(|s| s.reason), Some("private"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn png_round_trip_keeps_straight_alpha() {
        let rgba = [255, 0, 0, 255, 0, 0, 255, 0, 10, 200, 30, 128, 1, 2, 3, 255];
        assert_eq!(decode_png(&encode_png(2, 2, &rgba).unwrap()).unwrap(), (2, 2, rgba.to_vec()));
        assert!(decode_png(b"not a png").is_err());
    }

    /// Hand-built PNG (stored deflate) so every colour type is tested without an encoder.
    #[cfg(target_os = "windows")]
    fn png(w: u32, h: u32, depth: u8, ctype: u8, extra: &[(&[u8; 4], Vec<u8>)], rows: &[u8]) -> Vec<u8> {
        let crc = |d: &[u8]| !d.iter().fold(!0u32, |c, &b| (0..8).fold(c ^ b as u32, |c, _| (c >> 1) ^ (0xEDB8_8320 * (c & 1))));
        let chunk = |out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]| {
            out.extend((body.len() as u32).to_be_bytes());
            let start = out.len();
            out.extend(kind);
            out.extend(body);
            out.extend(crc(&out[start..]).to_be_bytes());
        };
        let (mut a, mut b) = (1u32, 0u32);
        rows.iter().for_each(|&x| { a = (a + x as u32) % 65521; b = (b + a) % 65521; });
        let z = [&[0x78, 1, 1][..], &(rows.len() as u16).to_le_bytes(), &(!(rows.len() as u16)).to_le_bytes(), rows, &(b << 16 | a).to_be_bytes()].concat();
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut out, b"IHDR", &[&w.to_be_bytes()[..], &h.to_be_bytes(), &[depth, ctype, 0, 0, 0]].concat());
        extra.iter().for_each(|(k, v)| chunk(&mut out, k, v));
        chunk(&mut out, b"IDAT", &z);
        chunk(&mut out, b"IEND", &[]);
        out
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn decode_png_handles_every_colour_type() {
        let near = |got: Vec<u8>, want: &[u8], what: &str| {
            assert!(got.len() == want.len() && got.iter().zip(want).all(|(g, w)| g.abs_diff(*w) <= 2), "{what}: {got:?} != {want:?}");
        };
        let px = |bytes: &[u8]| decode_png(bytes).unwrap_or_else(|e| panic!("{e}")).2;
        // 16-bit RGBA, straight alpha stays straight.
        near(px(&png(1, 1, 16, 6, &[], &[0, 0x12, 0x34, 0x80, 0, 0xFF, 0xFF, 0x80, 0x00])), &[0x12, 0x80, 0xFF, 0x80], "rgba16");
        // Palette with and without tRNS (index 1 half transparent).
        let plte = (b"PLTE", vec![255, 0, 0, 0, 0, 255]);
        near(px(&png(2, 1, 8, 3, &[(plte.0, plte.1.clone())], &[0, 0, 1])), &[255, 0, 0, 255, 0, 0, 255, 255], "palette");
        near(px(&png(2, 1, 8, 3, &[(plte.0, plte.1), (b"tRNS", vec![255, 128])], &[0, 0, 1])), &[255, 0, 0, 255, 0, 0, 255, 128], "palette+tRNS");
        // Gray 8, gray+alpha 8, gray 1-bit (bits MSB first: 1, 0).
        near(px(&png(2, 1, 8, 0, &[], &[0, 10, 200])), &[10, 10, 10, 255, 200, 200, 200, 255], "gray8");
        near(px(&png(1, 1, 8, 4, &[], &[0, 77, 100])), &[77, 77, 77, 100], "gray+alpha");
        near(px(&png(2, 1, 1, 0, &[], &[0, 0b1000_0000])), &[255, 255, 255, 255, 0, 0, 0, 255], "gray1");
        assert_eq!(decode_png(&png(2, 1, 8, 0, &[], &[0, 1, 2])).unwrap().0, 2);
    }

    /// A DIB: BITMAPINFOHEADER (40) or V5 (124) header, optional BI_BITFIELDS masks, then pixels.
    fn dib(header: u32, w: i32, h: i32, bits: u16, compression: u32, masks: [u32; 4], pixels: &[u8]) -> Vec<u8> {
        let mut d = [&header.to_le_bytes()[..], &w.to_le_bytes(), &h.to_le_bytes(), &1u16.to_le_bytes(), &bits.to_le_bytes(), &compression.to_le_bytes()].concat();
        d.resize(40, 0);
        if header >= 56 { d.extend(masks.iter().flat_map(|m| m.to_le_bytes())); }
        d.resize(header as usize, 0);
        d.extend(pixels);
        d
    }

    #[test]
    fn dib_fallback_decodes_24_and_32_bit() {
        // 24-bit bottom-up, 2x2, rows padded to 8 bytes: bottom row (blue, white) then top row (red, green).
        let rows = [255, 0, 0, 255, 255, 255, 0, 0, 0, 0, 255, 0, 255, 0, 0, 0];
        let (w, h, rgba) = dib_to_rgba(&dib(40, 2, 2, 24, 0, [0; 4], &rows)).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(rgba, [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255]);
        // 32-bit top-down V5 with BGRA masks keeps its alpha.
        let masks = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000];
        let (_, _, rgba) = dib_to_rgba(&dib(124, 1, -1, 32, 3, masks, &[30, 20, 10, 128])).unwrap();
        assert_eq!(rgba, [10, 20, 30, 128]);
        // 32-bit BI_RGB with all-zero alpha means opaque.
        assert_eq!(dib_to_rgba(&dib(40, 1, 1, 32, 0, [0; 4], &[3, 2, 1, 0])).unwrap().2, [1, 2, 3, 255]);
        // Unsupported depth, truncated pixels.
        assert!(dib_to_rgba(&dib(40, 1, 1, 8, 0, [0; 4], &[0; 4])).is_none());
        assert!(dib_to_rgba(&dib(40, 2, 2, 24, 0, [0; 4], &[0; 8])).is_none());
    }

    #[test]
    fn hdrop_round_trip_and_rtf_bytes() {
        let paths = vec!["C:\\Users\\a\\Résumé.pdf".to_owned(), "D:\\x y\\z.png".to_owned()];
        assert_eq!(paths_from_hdrop(&hdrop_from_paths(&paths)), paths);
        let rtf = [b'{', b'\\', b'r', 0xe9, 0x92, b'}'];
        assert_eq!(rtf_to_bytes(&rtf_from_bytes(&rtf)), rtf);
    }

    #[test]
    fn case_insensitive_match() {
        let n = |s: &str| s.to_lowercase().chars().collect::<Vec<_>>();
        assert!(contains_ci("Hello World", &n("o w")));
        assert!(contains_ci("STRASSE Ünï", &n("ÜNÏ")));
        assert!(!contains_ci("Hello", &n("help")));
        assert!(contains_ci("x", &[]));
    }

    /// The calculator's copy: one entry however often it is repeated, none while paused.
    #[test]
    fn our_own_text_is_stored_once_and_not_while_paused() {
        let dir = std::env::temp_dir().join(format!("pebl-clip-own-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let clip = Clipboard::load(dir.clone());
        assert!(clip.settings().empty);
        clip.remember("5.90551181102 ft");
        clip.remember("5.90551181102 ft");
        assert_eq!(clip.list("").len(), 1);
        assert!(!clip.settings().empty);
        clip.set_paused(true);
        clip.remember("PEBL-TEST");
        assert_eq!(clip.list("").len(), 1);
        clip.clear();
        assert!(clip.settings().empty);
        clip.flush();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn drag_payload_offers_paste_formats_and_live_files() {
        let dir = std::env::temp_dir().join(format!("pebl-clip-drag-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let real = dir.join("kept.txt");
        fs::write(&real, "x").unwrap();
        let esc = |p: &std::path::Path| p.display().to_string().replace('\\', "\\\\");
        let files = format!("{}\\n{}", esc(&real), esc(&dir.join("gone.txt")));
        let saved = format!(r#"{{"next_id":3,"paused":false,"limit":50,"entries":[{{"id":1,"kind":"text","pinned":false,"ts":1,"hash":5,"text":"Hello","width":0,"height":0,"thumb":null}},{{"id":2,"kind":"files","pinned":false,"ts":2,"hash":6,"text":"{files}","width":0,"height":0,"thumb":null}}]}}"#);
        fs::write(dir.join("history.json"), saved).unwrap();
        let clip = Clipboard::load(dir.clone());
        // Text: the same formats a paste gets, no files.
        let (formats, files) = clip.drag_payload(1).unwrap();
        assert_eq!(formats[0].0, 13);
        assert_eq!(formats[0].1, "Hello\0".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>());
        assert!(files.is_empty());
        // Files: only the ones still there are dragged as files.
        let (formats, files) = clip.drag_payload(2).unwrap();
        assert!(formats.iter().any(|f| f.0 == 15));
        assert_eq!(files, vec![real.clone()]);
        assert!(clip.drag_payload(9).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_format_migrates_to_files() {
        let dir = std::env::temp_dir().join(format!("pebl-clip-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let old = r#"{"next_id":3,"paused":false,"limit":50,"entries":[{"id":2,"kind":"text","pinned":false,"ts":1,"hash":5,"text":"Hi  there\nbob","html":"<b>x</b>","rtf":null,"width":0,"height":0,"thumb":null}]}"#;
        fs::write(dir.join("history.json"), old).unwrap();
        let clip = Clipboard::load(dir.clone());
        let views = clip.list("THERE");
        assert_eq!((views.len(), views[0].lines, views[0].rich, views[0].preview.as_str()), (1, 2, true, "Hi there bob"));
        assert_eq!(fs::read_to_string(dir.join("img").join("2.html")).unwrap(), "<b>x</b>");
        clip.flush();
        let json = fs::read_to_string(dir.join("history.json")).unwrap();
        assert!(!json.contains("<b>x</b>") && json.contains("\"has_html\":true"));
        clip.delete(2);
        assert!(!dir.join("img").join("2.html").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
