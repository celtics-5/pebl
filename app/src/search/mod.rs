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
