//! Folder change notifications: reading the raw records safely, and applying them to the index.

use super::{
    exclude::Exclusions,
    index::{DIR, Index},
};
use std::path::{Path, PathBuf};

/// FILE_ACTION_* (winnt.h).
pub const ADDED: u32 = 1;
pub const REMOVED: u32 = 2;
pub const RENAMED_OLD: u32 = 4;
pub const RENAMED_NEW: u32 = 5;

/// The records of a FILE_NOTIFY_INFORMATION buffer as (action, UTF-16 relative path); `None` if anything is off.
pub fn parse(buffer: &[u8]) -> Option<Vec<(u32, Vec<u16>)>> {
    let word = |at: usize| buffer.get(at..at.checked_add(4)?).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        let (next, action, length) = (word(at)?, word(at + 4)?, word(at + 8)?);
        if length % 2 != 0 {
            return None;
        }
        let name = buffer.get(at + 12..(at + 12).checked_add(length)?)?;
        out.push((action as u32, name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()));
        if next == 0 {
            return Some(out);
        }
        if next < 12 + length {
            return None;
        }
        at = at.checked_add(next)?;
    }
}

/// What a path on disk is now.
#[derive(Clone, Copy)]
pub struct Probe {
    pub dir: bool,
    /// Hidden system: not indexed.
    pub skipped: bool,
}

#[derive(Default, Debug, PartialEq)]
pub struct Applied {
    /// New folders (relative to the root) whose contents are still to be walked.
    pub walk: Vec<PathBuf>,
    /// The index may have lost track: walk the whole root again.
    pub rescan: bool,
}

/// A name that looks like an 8.3 short one (`REPORT~1.TXT`): Windows may report either form.
fn short_name(path: &Path) -> bool {
    path.components().any(|c| {
        let b = c.as_os_str().as_encoded_bytes();
        b.windows(2).any(|w| w[0] == b'~' && w[1].is_ascii_digit())
    })
}

struct Tree<'a, P: Fn(&Path) -> Option<Probe>> {
    index: &'a mut Index,
    root: u32,
    root_path: &'a Path,
    exclusions: &'a Exclusions,
    probe: P,
    out: Applied,
}

impl<P: Fn(&Path) -> Option<Probe>> Tree<'_, P> {
    fn excluded(&self, relative: &Path, dir: bool) -> bool {
        let parts = relative.components().count();
        relative.components().enumerate().any(|(i, c)| (i + 1 < parts || dir) && Exclusions::name(c.as_os_str())) || self.exclusions.path(&self.root_path.join(relative))
    }

    fn lookup(&self, relative: &Path) -> Option<u32> {
        self.index.resolve(self.root, relative)
    }

    /// The folder holding `relative`; asks for a rescan if it should be known and is not.
    fn parent(&mut self, relative: &Path) -> Option<u32> {
        let parent = relative.parent()?;
        let found = self.lookup(parent);
        if found.is_none() {
            // Below a hidden system folder nothing is indexed; any other gap means the index missed something.
            let hidden = parent.ancestors().filter(|a| !a.as_os_str().is_empty()).any(|a| (self.probe)(&self.root_path.join(a)).is_some_and(|p| p.skipped));
            self.out.rescan |= !hidden;
        }
        found
    }

    fn add(&mut self, relative: &Path) {
        let Some(now) = (self.probe)(&self.root_path.join(relative)) else { return };
        if now.skipped || self.excluded(relative, now.dir) {
            return;
        }
        if short_name(relative) {
            self.out.rescan = true;
            return;
        }
        let (Some(parent), Some(name)) = (self.parent(relative), relative.file_name()) else { return };
        if self.index.find_child(parent, name).is_none() && self.index.add(parent, name, now.dir).is_some() && now.dir {
            self.out.walk.push(relative.to_owned());
        }
    }

    fn remove(&mut self, relative: &Path) {
        match self.lookup(relative) {
            Some(id) => self.index.remove(id),
            None => self.out.rescan |= short_name(relative),
        }
    }

    fn rename(&mut self, from: &Path, to: &Path) {
        let Some(id) = self.lookup(from) else {
            self.out.rescan |= short_name(from);
            return self.add(to);
        };
        let now = (self.probe)(&self.root_path.join(to));
        if now.is_none_or(|p| p.skipped) || self.excluded(to, self.index.flags(id) & DIR != 0) || short_name(to) {
            self.index.remove(id);
            self.out.rescan |= short_name(to);
            return;
        }
        match (self.parent(to), to.file_name()) {
            (Some(parent), Some(name)) => {
                // Something replaced: it goes first.
                if let Some(old) = self.index.find_child(parent, name).filter(|&old| old != id) {
                    self.index.remove(old);
                }
                self.index.rename(id, parent, name);
            }
            _ => self.index.remove(id),
        }
    }
}

/// Applies one batch of changes under `root`. `probe` looks at the disk.
pub fn apply(index: &mut Index, root: u32, root_path: &Path, changes: &[(u32, PathBuf)], exclusions: &Exclusions, probe: impl Fn(&Path) -> Option<Probe>) -> Applied {
    let mut tree = Tree { index, root, root_path, exclusions, probe, out: Applied::default() };
    let mut old: Option<&Path> = None;
    for (action, path) in changes {
        // An old name whose new one does not follow was moved out.
        if *action != RENAMED_NEW
            && let Some(from) = old.take()
        {
            tree.remove(from);
        }
        match *action {
            ADDED => tree.add(path),
            REMOVED => tree.remove(path),
            RENAMED_OLD => old = Some(path),
            RENAMED_NEW => match old.take() {
                Some(from) => tree.rename(from, path),
                None => tree.add(path),
            },
            _ => {}
        }
    }
    if let Some(from) = old {
        tree.remove(from);
    }
    let out = tree.out;
    index.settle();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn record(next: u32, action: u32, name: &str) -> Vec<u8> {
        let wide: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut v: Vec<u8> = [next, action, wide.len() as u32].iter().flat_map(|x| x.to_le_bytes()).collect();
        v.extend(wide);
        v
    }

    #[test]
    fn parses_records_and_rejects_bad_ones() {
        let mut buffer = record(16, ADDED, "ab");
        buffer.extend(record(0, REMOVED, "c"));
        let got = parse(&buffer).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].0, String::from_utf16_lossy(&got[0].1)), (ADDED, "ab".into()));
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&buffer[..10]), None);
        assert_eq!(parse(&record(0, ADDED, "abcd")[..14]), None, "name past the end");
        assert_eq!(parse(&record(4, ADDED, "abcd")), None, "next inside this record");
        assert_eq!(parse(&record(4000, ADDED, "a")), None, "next past the end");
        let mut odd = record(0, ADDED, "a");
        odd[8] = 1;
        assert_eq!(parse(&odd), None);
    }

    /// A fake disk: relative path -> folder?
    struct Disk(HashMap<PathBuf, Probe>);
    impl Disk {
        fn new(entries: &[(&str, bool)]) -> Disk {
            Disk(entries.iter().map(|&(p, dir)| (Path::new("/root").join(p), Probe { dir, skipped: false })).collect())
        }
    }

    fn run(ix: &mut Index, disk: &Disk, changes: &[(u32, &str)]) -> Applied {
        let changes: Vec<(u32, PathBuf)> = changes.iter().map(|&(a, p)| (a, PathBuf::from(p))).collect();
        apply(ix, 0, Path::new("/root"), &changes, &Exclusions::default(), |p| disk.0.get(p).copied())
    }

    fn names(ix: &Index) -> Vec<String> {
        let mut v: Vec<String> = (0..ix.len() as u32)
            .filter(|&i| ix.searchable(i))
            .map(|i| ix.path(i).unwrap().strip_prefix("/root").unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn create_rename_move_delete() {
        let mut ix = Index::default();
        ix.add_root(PathBuf::from("/root"), false);
        let disk = Disk::new(&[("d", true), ("d/a.txt", false), ("e", true), ("e/b.txt", false)]);
        let out = run(&mut ix, &disk, &[(ADDED, "d"), (ADDED, "d/a.txt"), (ADDED, "d/a.txt"), (ADDED, "gone.txt")]);
        assert_eq!(out.walk, [PathBuf::from("d")]);
        assert!(!out.rescan);
        assert_eq!(names(&ix), ["d", "d/a.txt"]);
        run(&mut ix, &disk, &[(RENAMED_OLD, "d"), (RENAMED_NEW, "e")]);
        assert_eq!(names(&ix), ["e", "e/a.txt"]);
        run(&mut ix, &disk, &[(ADDED, "e/b.txt"), (RENAMED_OLD, "e/a.txt")]);
        assert_eq!(names(&ix), ["e", "e/b.txt"], "an unmatched old name is a removal");
        run(&mut ix, &disk, &[(REMOVED, "e")]);
        assert!(names(&ix).is_empty());
    }

    #[test]
    fn excluded_places_are_ignored_and_gaps_ask_for_a_rescan() {
        let mut ix = Index::default();
        ix.add_root(PathBuf::from("/root"), false);
        let mut disk = Disk::new(&[("node_modules", true), ("node_modules/x.js", false), ("target", false), ("lost/y.txt", false), ("LONGNA~1.TXT", false), ("h/z", false), ("a.txt", false)]);
        disk.0.insert(PathBuf::from("/root/h"), Probe { dir: true, skipped: true });
        assert_eq!(run(&mut ix, &disk, &[(ADDED, "node_modules"), (ADDED, "node_modules/x.js"), (ADDED, "h/z")]), Applied::default());
        run(&mut ix, &disk, &[(ADDED, "target")]);
        assert_eq!(names(&ix), ["target"], "only folders are skipped by name");
        assert!(run(&mut ix, &disk, &[(ADDED, "lost/y.txt")]).rescan);
        assert!(run(&mut ix, &disk, &[(ADDED, "LONGNA~1.TXT")]).rescan);
        assert!(run(&mut ix, &disk, &[(REMOVED, "OTHERN~2")]).rescan);
        assert!(!run(&mut ix, &disk, &[(REMOVED, "never-there.txt")]).rescan);
        run(&mut ix, &disk, &[(ADDED, "a.txt"), (RENAMED_OLD, "a.txt"), (RENAMED_NEW, "node_modules/x.js")]);
        assert_eq!(names(&ix), ["target"], "moved into an excluded folder");
    }
}
