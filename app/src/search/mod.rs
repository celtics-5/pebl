//! File search. This level is portable (the compact index, exclusion rules, matching, the walk, how change events
//! update the index, the Full Drive rules, its protocol and its volume index); `win` runs it on Windows. Nothing here
//! writes names or paths anywhere: no logs, no cache file.

pub mod changes;
pub mod drive;
pub mod exclude;
pub mod index;
pub mod mode;
pub mod proto;
pub mod rank;
pub mod usn;
pub mod walk;
#[cfg(target_os = "windows")]
pub mod win;

use std::path::PathBuf;

/// Results shown at once.
pub const TOP: usize = 25;

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// The match's rank, for merging lists from two indexes.
    pub score: u32,
    pub name: String,
    /// The folder it is in, as shown.
    pub parent: String,
    pub path: PathBuf,
    pub dir: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Status {
    pub files: usize,
    pub bytes: usize,
    /// The first pass (or a rebuild) is still running.
    pub indexing: bool,
    /// Files seen by that pass so far.
    pub scanned: usize,
    /// Folders or drives that could not be read.
    pub offline: usize,
    /// Drives indexed once, without live updates (no change journal).
    pub frozen: usize,
}

/// How a match is shown: a shortcut without its `.lnk`, its folder relative to `home`.
pub fn row(index: &index::Index, found: rank::Match, home: Option<&std::path::Path>) -> Option<Row> {
    let path = index.path(found.id)?;
    let mut name = path.file_name()?.to_string_lossy().into_owned();
    if index.flags(found.id) & index::APP != 0 && rank::is_shortcut(name.as_bytes()) {
        name.truncate(name.len() - 4);
    }
    let parent = path.parent()?;
    let shown = home.and_then(|h| parent.strip_prefix(h).ok()).filter(|p| !p.as_os_str().is_empty()).unwrap_or(parent);
    Some(Row { score: found.score, name, parent: shown.to_string_lossy().into_owned(), dir: index.flags(found.id) & index::DIR != 0, path })
}

