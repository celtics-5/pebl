//! A whole volume's index, built from its file table records and kept up to date from its change journal. Entries are
//! found by record number through one flat table.

use super::{
    exclude::Exclusions,
    index::{DIR, Index},
    usn,
};
use std::{ffi::OsStr, path::PathBuf};

const NONE: u32 = u32::MAX;
/// Record numbers past this are not believed (a volume holds far fewer files).
const MAX_RECORD: u64 = 1 << 28;
const HIDDEN_SYSTEM: u32 = 2 | 4;
const DIRECTORY: u32 = 0x10;

/// What is left out of a volume.
#[derive(Clone, Default)]
pub struct Filter {
    /// The folder name of the asking user's profile under `\Users`: other users' folders are left out.
    pub profile: Option<String>,
    /// Folders left out, relative to the volume's root.
    pub excluded: Vec<PathBuf>,
    /// Folders whose shortcuts are apps, relative to the root.
    pub apps: Vec<PathBuf>,
}

impl Filter {
    fn skips(&self, name: &OsStr, dir: bool, attributes: u32, in_users: bool) -> bool {
        attributes & HIDDEN_SYSTEM == HIDDEN_SYSTEM
            || (dir && Exclusions::name(name))
            || (in_users && dir && !name.eq_ignore_ascii_case("Public") && !self.profile.as_deref().is_some_and(|p| name.eq_ignore_ascii_case(p)))
    }
}

struct Raw {
    id: u32,
    parent: u32,
    attributes: u32,
    name_at: u32,
    name_len: u16,
}

/// Collects a volume's records (in any order), then builds the index from the root down.
#[derive(Default)]
pub struct Builder {
    records: Vec<Raw>,
    names: Vec<u8>,
}

impl Builder {
    pub fn push(&mut self, id: u64, parent: u64, attributes: u32, name: &OsStr) {
        let bytes = name.as_encoded_bytes();
        let (Some(id), Some(parent), Ok(name_at), Ok(name_len)) = (number(id), number(parent), u32::try_from(self.names.len()), u16::try_from(bytes.len())) else { return };
        if u64::from(id) == usn::ROOT_RECORD {
            return;
        }
        self.names.extend_from_slice(bytes);
        self.records.push(Raw { id, parent, attributes, name_at, name_len });
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn finish(mut self, root: PathBuf, filter: Filter) -> Volume {
        self.records.sort_unstable_by_key(|r| r.parent);
        let highest = self.records.iter().map(|r| r.id).max().unwrap_or(0).max(usn::ROOT_RECORD as u32);
        let mut volume = Volume { index: Index::default(), map: vec![NONE; highest as usize + 1], users: NONE, filter };
        let top = volume.index.add_root(root, false);
        volume.map[usn::ROOT_RECORD as usize] = top;
        // Folders waiting for their contents. A record reachable twice is taken once, so loops cannot happen.
        let mut folders = vec![usn::ROOT_RECORD as u32];
        while let Some(folder) = folders.pop() {
            let parent = volume.map[folder as usize];
            let in_users = parent == volume.users;
            let start = self.records.partition_point(|r| r.parent < folder);
            for r in self.records[start..].iter().take_while(|r| r.parent == folder) {
                // SAFETY: a whole `as_encoded_bytes` result, stored and sliced unchanged.
                let name = unsafe { OsStr::from_encoded_bytes_unchecked(&self.names[r.name_at as usize..][..usize::from(r.name_len)]) };
                let dir = r.attributes & DIRECTORY != 0;
                if volume.map[r.id as usize] != NONE || volume.filter.skips(name, dir, r.attributes, in_users) {
                    continue;
                }
                let Some(id) = volume.index.add(parent, name, dir) else { break };
                volume.map[r.id as usize] = id;
                if dir {
                    if parent == top && name.eq_ignore_ascii_case("Users") {
                        volume.users = id;
                    }
                    folders.push(r.id);
                }
            }
        }
        drop(self);
        volume.mark();
        volume.index.shrink();
        volume
    }
}

fn number(record: u64) -> Option<u32> {
    (record < MAX_RECORD).then_some(record as u32)
}

pub struct Volume {
    pub index: Index,
    /// Record number to index id.
    map: Vec<u32>,
    /// The `\Users` folder's id.
    users: u32,
    filter: Filter,
}

impl Volume {
    /// Removes the excluded folders and marks the app folders.
    fn mark(&mut self) {
        let Some(top) = self.index.root(0) else { return };
        let apps: Vec<u32> = self.filter.apps.iter().filter_map(|p| self.index.resolve(top, p)).collect();
        for id in apps {
            self.index.mark_app(id);
        }
        let gone: Vec<u32> = self.filter.excluded.iter().filter_map(|p| self.index.resolve(top, p)).filter(|&id| id != top).collect();
        for id in gone {
            self.index.remove(id);
        }
        self.settle();
    }

    pub fn bytes(&self) -> usize {
        self.index.bytes() + self.map.capacity() * size_of::<u32>()
    }

    /// The live entry of a record.
    fn find(&self, record: u32) -> Option<u32> {
        let id = *self.map.get(record as usize)?;
        (id != NONE && self.index.flags(id) & super::index::DEAD == 0).then_some(id)
    }

    /// One change from the journal. `true` if the volume should be indexed again: a folder appeared whose contents were
    /// never listed (restored from the Recycle Bin, or renamed from an excluded name).
    // shortcut: that rebuilds the whole volume (cost unmeasured on a real one); list just that folder if it shows.
    // shortcut: a file with several hard links appears under one folder only; read the other names if it matters.
    pub fn change(&mut self, record: &usn::Record, name: &OsStr) -> bool {
        let (Some(number_of), Some(parent)) = (number(record.id), number(record.parent)) else { return false };
        if u64::from(number_of) == usn::ROOT_RECORD {
            return false;
        }
        let known = self.find(number_of);
        if record.reason & usn::DELETE != 0 {
            if let Some(id) = known {
                self.index.remove(id);
                self.map[number_of as usize] = NONE;
            }
            return false;
        }
        // The old half of a rename: the new name follows.
        if record.reason & usn::RENAME_OLD != 0 && record.reason & usn::RENAME_NEW == 0 {
            return false;
        }
        let dir = record.attributes & DIRECTORY != 0;
        let parent = self.find(parent).filter(|&p| self.index.flags(p) & DIR != 0);
        let wanted = parent.filter(|&p| !self.filter.skips(name, dir, record.attributes, p == self.users) && !self.excluded(p, name, dir));
        match (known, wanted) {
            (Some(id), None) => {
                self.index.remove(id);
                self.map[number_of as usize] = NONE;
            }
            (Some(id), Some(parent)) => {
                if self.index.parent(id) != Some(parent) || self.index.name(id) != name.as_encoded_bytes() {
                    self.index.rename(id, parent, name);
                }
            }
            (None, Some(parent)) => {
                if let Some(id) = self.index.add(parent, name, dir) {
                    if self.map.len() <= number_of as usize {
                        self.map.resize(number_of as usize + 1, NONE);
                    }
                    self.map[number_of as usize] = id;
                    return dir && record.reason & usn::CREATE == 0;
                }
            }
            (None, None) => {}
        }
        false
    }

    fn excluded(&self, parent: u32, name: &OsStr, dir: bool) -> bool {
        dir && !self.filter.excluded.is_empty()
            && self.index.path(parent).is_some_and(|mut p| {
                p.push(name);
                self.index.root(0).and_then(|top| self.index.path(top)).and_then(|root| p.strip_prefix(root).ok().map(|r| r.to_owned())).is_some_and(|rel| {
                    self.filter.excluded.iter().any(|e| e.as_os_str().eq_ignore_ascii_case(&rel))
                })
            })
    }

    /// After a batch of changes: drops what lay under removed folders, and renumbers if the index was compacted.
    pub fn settle(&mut self) {
        if let Some(moved) = self.index.settle() {
            let at = |id: u32| moved.get(id as usize).copied().unwrap_or(NONE);
            for id in &mut self.map {
                *id = at(*id);
            }
            self.users = at(self.users);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(filter: Filter, records: &[(u64, u64, u32, &str)]) -> Volume {
        let mut b = Builder::default();
        for &(id, parent, attributes, name) in records {
            b.push(id, parent, attributes, OsStr::new(name));
        }
        b.finish(PathBuf::from("C"), filter)
    }

    fn names(v: &Volume) -> Vec<String> {
        let mut out: Vec<String> = (0..v.index.len() as u32).filter(|&i| v.index.searchable(i)).map(|i| v.index.path(i).unwrap().to_string_lossy().replace('\\', "/")).collect();
        out.sort();
        out
    }

    const D: u32 = DIRECTORY;

    fn sample() -> Volume {
        let filter = Filter { profile: Some("me".into()), excluded: vec![PathBuf::from("Users").join("me").join("Temp")], apps: vec![PathBuf::from("Menu")] };
        // Children before parents, as the file table may list them.
        volume(filter, &[
            (31, 30, 0x20, "pebl-a.txt"),
            (30, 21, D, "docs"),
            (20, 5, D, "Users"),
            (21, 20, D, "me"),
            (22, 20, D, "other"),
            (23, 22, 0x20, "pebl-secret.txt"),
            (24, 20, D, "Public"),
            (25, 21, D, "Temp"),
            (26, 25, 0x20, "pebl-temp.txt"),
            (40, 5, D, "node_modules"),
            (41, 40, 0x20, "pebl-noise.js"),
            (42, 5, HIDDEN_SYSTEM, "pagefile.sys"),
            (43, 44, D, "loop-a"),
            (44, 43, D, "loop-b"),
            (50, 5, D, "Menu"),
            (51, 50, 0x20, "App.lnk"),
        ])
    }

    #[test]
    fn builds_from_records_in_any_order() {
        let v = sample();
        assert_eq!(names(&v), ["C/Menu", "C/Menu/App.lnk", "C/Users", "C/Users/Public", "C/Users/me", "C/Users/me/docs", "C/Users/me/docs/pebl-a.txt"]);
        let app = v.find(51).unwrap();
        assert!(v.index.flags(app) & super::super::index::APP != 0);
        assert!(v.bytes() > 0);
    }

    fn change(v: &mut Volume, id: u64, parent: u64, reason: u32, attributes: u32, name: &str) -> bool {
        let again = v.change(&usn::Record { id, parent, reason, attributes, name: &[] }, OsStr::new(name));
        v.settle();
        again
    }

    #[test]
    fn follows_the_journal() {
        let mut v = sample();
        assert!(!change(&mut v, 60, 30, usn::CREATE, 0x20, "pebl-new.txt"));
        assert!(names(&v).contains(&"C/Users/me/docs/pebl-new.txt".into()));
        // Rename (old then new), then a move into the folder above.
        change(&mut v, 60, 30, usn::RENAME_OLD, 0x20, "pebl-new.txt");
        change(&mut v, 60, 30, usn::RENAME_NEW, 0x20, "pebl-renamed.txt");
        change(&mut v, 30, 20 + 1, usn::RENAME_NEW, D, "papers");
        assert!(names(&v).contains(&"C/Users/me/papers/pebl-renamed.txt".into()));
        change(&mut v, 60, 30, usn::DELETE, 0x20, "pebl-renamed.txt");
        assert!(!names(&v).iter().any(|n| n.contains("renamed")));
        // Into an excluded place: gone with its contents. Back out: listed again only by a rebuild.
        change(&mut v, 30, 40, usn::RENAME_NEW, D, "papers");
        assert!(!names(&v).iter().any(|n| n.contains("papers") || n.contains("pebl-a")));
        assert!(change(&mut v, 30, 21, usn::RENAME_NEW, D, "papers"));
        // Excluded, other users' and hidden system things never appear.
        change(&mut v, 61, 20, usn::CREATE, D, "third");
        change(&mut v, 62, 21, usn::CREATE, D, "Temp");
        change(&mut v, 63, 5, usn::CREATE, D, ".git");
        change(&mut v, 64, 5, usn::CREATE, HIDDEN_SYSTEM, "x.sys");
        change(&mut v, 5, 5, usn::DELETE, D, ".");
        change(&mut v, u64::MAX >> 16, 5, usn::CREATE, 0x20, "far");
        let all = names(&v).join(" ");
        assert!(!["third", "Temp", ".git", "x.sys", "far"].iter().any(|n| all.contains(n)), "{all}");
    }

    #[test]
    fn compaction_keeps_the_record_table_right() {
        let mut records = vec![(30, 5, D, "docs".to_string()), (31, 5, D, "big".to_string()), (32, 30, 0x20, "keep.txt".to_string())];
        records.extend((0..3000).map(|n| (100 + n, 31, 0x20, format!("f{n}"))));
        let borrowed: Vec<(u64, u64, u32, &str)> = records.iter().map(|r| (r.0, r.1, r.2, r.3.as_str())).collect();
        let mut v = volume(Filter::default(), &borrowed);
        change(&mut v, 31, 5, usn::DELETE, D, "big");
        assert!(v.index.len() < 100, "compacted");
        change(&mut v, 32, 30, usn::RENAME_NEW, 0x20, "kept.txt");
        assert_eq!(names(&v), ["C/docs", "C/docs/kept.txt"]);
    }
}
