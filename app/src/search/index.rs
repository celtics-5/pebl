//! The index: one small record per file or folder, names back to back in one buffer, folders referred to by id. Only
//! roots keep a path; every other path is built on demand.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

pub const DIR: u16 = 1;
pub const DEAD: u16 = 2;
pub const ROOT: u16 = 4;
/// Under a Start Menu root: ranks higher.
pub const APP: u16 = 8;

/// No parent (a root).
const NONE: u32 = u32::MAX;
/// Path walks stop here, so a damaged parent chain cannot loop.
const MAX_DEPTH: usize = 256;

#[derive(Clone, Copy)]
struct Entry {
    parent: u32,
    name_off: u32,
    name_len: u16,
    flags: u16,
}

#[derive(Default)]
pub struct Index {
    entries: Vec<Entry>,
    /// Which characters each name holds (`rank::mask`): most names are rejected on this alone.
    masks: Vec<u32>,
    /// Names exactly as the system gave them (`OsStr` encoded bytes), so odd names still open.
    names: Vec<u8>,
    roots: Vec<(u32, PathBuf)>,
    dead: usize,
    /// Name bytes no entry points at any more (renames).
    waste: usize,
    /// A folder was removed: its descendants are dropped by the next `settle`.
    orphans: bool,
    /// Changes with every edit, so remembered ids and matches can be told stale.
    pub version: u64,
}

impl Index {
    pub fn add_root(&mut self, path: PathBuf, app: bool) -> u32 {
        let id = self.entries.len() as u32;
        self.entries.push(Entry { parent: NONE, name_off: 0, name_len: 0, flags: DIR | ROOT | if app { APP } else { 0 } });
        self.masks.push(0);
        self.roots.push((id, path));
        self.version += 1;
        id
    }

    /// Adds a name under `parent`; `None` once the index is full (4 G entries or name bytes).
    pub fn add(&mut self, parent: u32, name: &OsStr, dir: bool) -> Option<u32> {
        let app = self.entries.get(parent as usize)?.flags & APP;
        let (name_off, name_len, mask) = self.push_name(name)?;
        let id = u32::try_from(self.entries.len()).ok().filter(|&id| id != NONE)?;
        self.entries.push(Entry { parent, name_off, name_len, flags: app | if dir { DIR } else { 0 } });
        self.masks.push(mask);
        self.version += 1;
        Some(id)
    }

    fn push_name(&mut self, name: &OsStr) -> Option<(u32, u16, u32)> {
        let bytes = name.as_encoded_bytes();
        let off = u32::try_from(self.names.len()).ok()?;
        let len = u16::try_from(bytes.len()).ok()?;
        off.checked_add(u32::from(len))?;
        self.names.extend_from_slice(bytes);
        Some((off, len, super::rank::mask(&String::from_utf8_lossy(bytes))))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Live files and folders (roots not counted).
    pub fn files(&self) -> usize {
        self.entries.len() - self.dead - self.roots.len()
    }

    /// Heap bytes held.
    pub fn bytes(&self) -> usize {
        self.entries.capacity() * size_of::<Entry>() + self.masks.capacity() * size_of::<u32>() + self.names.capacity()
    }

    /// Empties it, keeping the version moving.
    pub fn reset(&mut self) {
        *self = Index { version: self.version + 1, ..Index::default() };
    }

    /// The id of the `n`th root added.
    pub fn root(&self, n: usize) -> Option<u32> {
        self.roots.get(n).map(|r| r.0)
    }

    pub fn flags(&self, id: u32) -> u16 {
        self.entries.get(id as usize).map_or(DEAD, |e| e.flags)
    }

    /// A file or folder that matching may return.
    pub fn searchable(&self, id: u32) -> bool {
        self.flags(id) & (DEAD | ROOT) == 0
    }

    pub fn parent(&self, id: u32) -> Option<u32> {
        self.entries.get(id as usize).map(|e| e.parent)
    }

    pub fn mask(&self, id: u32) -> u32 {
        self.masks[id as usize]
    }

    pub fn name(&self, id: u32) -> &[u8] {
        let e = &self.entries[id as usize];
        &self.names[e.name_off as usize..e.name_off as usize + usize::from(e.name_len)]
    }

    fn os_name(&self, id: u32) -> &OsStr {
        // SAFETY: the bytes are a whole `as_encoded_bytes` result, stored and sliced unchanged.
        unsafe { OsStr::from_encoded_bytes_unchecked(self.name(id)) }
    }

    /// The child of `parent` called `name` (Windows names ignore case; an exact match wins).
    // shortcut: a linear scan (0.02 ms at 100 k entries); bursts rescan instead. A map if single changes ever cost much.
    pub fn find_child(&self, parent: u32, name: &OsStr) -> Option<u32> {
        let wanted = name.as_encoded_bytes();
        let mut loose = None;
        for (i, e) in self.entries.iter().enumerate() {
            if e.parent != parent || e.flags & DEAD != 0 || usize::from(e.name_len) != wanted.len() {
                continue;
            }
            let have = self.name(i as u32);
            if have == wanted {
                return Some(i as u32);
            }
            if loose.is_none() && have.eq_ignore_ascii_case(wanted) {
                loose = Some(i as u32);
            }
        }
        loose
    }

    /// The entry at `relative` under `root`.
    pub fn resolve(&self, root: u32, relative: &Path) -> Option<u32> {
        relative.components().try_fold(root, |at, part| self.find_child(at, part.as_os_str()))
    }

    pub fn remove(&mut self, id: u32) {
        let Some(e) = self.entries.get_mut(id as usize) else { return };
        if e.flags & (DEAD | ROOT) != 0 {
            return;
        }
        e.flags |= DEAD;
        self.orphans |= e.flags & DIR != 0;
        self.dead += 1;
        self.version += 1;
    }

    /// Marks `id` and everything under it as an app folder.
    pub fn mark_app(&mut self, id: u32) {
        let Some(e) = self.entries.get_mut(id as usize) else { return };
        e.flags |= APP;
        // A folder's contents may be listed before it.
        let mut more = true;
        while more {
            more = false;
            for i in 0..self.entries.len() {
                let e = self.entries[i];
                if e.flags & APP == 0 && e.parent != NONE && self.flags(e.parent) & APP != 0 {
                    self.entries[i].flags |= APP;
                    more = true;
                }
            }
        }
        self.version += 1;
    }

    /// Everything under `id`.
    pub fn remove_children(&mut self, id: u32) {
        for i in 0..self.entries.len() as u32 {
            if self.entries[i as usize].parent == id {
                self.remove(i);
            }
        }
        self.settle();
    }

    /// Moves and/or renames; a folder's contents follow it.
    pub fn rename(&mut self, id: u32, parent: u32, name: &OsStr) {
        if !self.searchable(id) || parent == id {
            return;
        }
        let Some(app) = self.entries.get(parent as usize).map(|e| e.flags & APP) else { return };
        let Some((name_off, name_len, mask)) = self.push_name(name) else { return };
        let e = &mut self.entries[id as usize];
        self.waste += usize::from(e.name_len);
        *e = Entry { parent, name_off, name_len, flags: e.flags & !APP | app };
        self.masks[id as usize] = mask;
        self.version += 1;
    }

    /// Replaces what is under `at` with what is under `sub`'s first root.
    pub fn graft(&mut self, at: u32, sub: &Index) {
        let Some(&(top, _)) = sub.roots.first() else { return };
        self.remove_children(at);
        // A walk lists a folder before its contents, so every parent is already mapped.
        let mut map = vec![NONE; sub.entries.len()];
        map[top as usize] = at;
        for (i, e) in sub.entries.iter().enumerate() {
            if e.flags & (DEAD | ROOT) == 0
                && let Some(&parent) = map.get(e.parent as usize)
                && parent != NONE
                && let Some(id) = self.add(parent, sub.os_name(i as u32), e.flags & DIR != 0)
            {
                map[i] = id;
            }
        }
        self.compact_if_sparse();
    }

    /// Drops the descendants of removed folders, and the dead records once they are many. Returns old id -> new id
    /// (`u32::MAX`: gone) if that renumbered the entries.
    pub fn settle(&mut self) -> Option<Vec<u32>> {
        while std::mem::take(&mut self.orphans) {
            for i in 0..self.entries.len() {
                let e = self.entries[i];
                if e.flags & DEAD == 0 && e.parent != NONE && self.flags(e.parent) & DEAD != 0 {
                    self.entries[i].flags |= DEAD;
                    self.dead += 1;
                    self.version += 1;
                    self.orphans |= e.flags & DIR != 0;
                }
            }
        }
        self.compact_if_sparse()
    }

    fn compact_if_sparse(&mut self) -> Option<Vec<u32>> {
        if self.orphans || (self.dead <= 1024.max(self.entries.len() / 4) && self.waste <= 65536.max(self.names.len() / 4)) {
            return None;
        }
        let mut map = vec![NONE; self.entries.len()];
        let mut next = 0;
        for (i, e) in self.entries.iter().enumerate() {
            if e.flags & DEAD == 0 {
                map[i] = next;
                next += 1;
            }
        }
        let mut out = Index { version: self.version + 1, ..Index::default() };
        out.entries.reserve_exact(next as usize);
        out.masks.reserve_exact(next as usize);
        for (i, e) in self.entries.iter().enumerate() {
            if map[i] == NONE {
                continue;
            }
            let name = self.name(i as u32);
            let parent = if e.parent == NONE { NONE } else { map[e.parent as usize] };
            out.entries.push(Entry { parent, name_off: out.names.len() as u32, ..*e });
            out.masks.push(self.masks[i]);
            out.names.extend_from_slice(name);
        }
        out.names.shrink_to_fit();
        out.roots = self.roots.iter().map(|(id, path)| (map[*id as usize], path.clone())).collect();
        *self = out;
        Some(map)
    }

    pub fn shrink(&mut self) {
        self.entries.shrink_to_fit();
        self.masks.shrink_to_fit();
        self.names.shrink_to_fit();
    }

    /// The full path of a live entry.
    pub fn path(&self, id: u32) -> Option<PathBuf> {
        let mut parts = Vec::new();
        let mut at = id;
        for _ in 0..MAX_DEPTH {
            let e = self.entries.get(at as usize)?;
            if e.flags & DEAD != 0 {
                return None;
            }
            if e.flags & ROOT != 0 {
                let mut path = self.roots.iter().find(|r| r.0 == at)?.1.clone();
                path.extend(parts.iter().rev().map(|&p| self.os_name(p)));
                return Some(path);
            }
            parts.push(at);
            at = e.parent;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(ix: &Index) -> Vec<String> {
        let mut v: Vec<String> = (0..ix.len() as u32).filter(|&i| ix.searchable(i)).map(|i| ix.path(i).unwrap().to_string_lossy().replace('\\', "/")).collect();
        v.sort();
        v
    }

    fn sample() -> (Index, u32, u32) {
        let mut ix = Index::default();
        let root = ix.add_root(PathBuf::from("r"), false);
        let docs = ix.add(root, OsStr::new("docs"), true).unwrap();
        ix.add(docs, OsStr::new("a.txt"), false).unwrap();
        ix.add(root, OsStr::new("b.txt"), false).unwrap();
        (ix, root, docs)
    }

    #[test]
    fn insert_and_paths() {
        let (ix, root, docs) = sample();
        assert_eq!(names(&ix), ["r/b.txt", "r/docs", "r/docs/a.txt"]);
        assert_eq!(ix.resolve(root, Path::new("DOCS/A.TXT")), ix.find_child(docs, OsStr::new("a.txt")));
        assert_eq!(ix.files(), 3);
        assert_eq!(ix.path(99), None);
    }

    #[test]
    fn renaming_and_moving_a_folder_carries_its_contents() {
        let (mut ix, root, docs) = sample();
        let other = ix.add(root, OsStr::new("other"), true).unwrap();
        ix.rename(docs, other, OsStr::new("papers"));
        assert_eq!(names(&ix), ["r/b.txt", "r/other", "r/other/papers", "r/other/papers/a.txt"]);
        // The destination comes after the moved folder, and removing it still takes everything.
        ix.remove(other);
        ix.settle();
        assert_eq!(names(&ix), ["r/b.txt"]);
        assert_eq!(ix.files(), 1);
    }

    #[test]
    fn roots_stay_and_compaction_keeps_paths() {
        let (mut ix, root, docs) = sample();
        ix.remove(root);
        assert_eq!(ix.files(), 3);
        for n in 0..3000 {
            ix.add(docs, OsStr::new(&format!("f{n}")), false).unwrap();
        }
        let before = ix.len();
        ix.remove_children(docs);
        assert!(ix.len() < before, "compacted");
        assert_eq!(names(&ix), ["r/b.txt", "r/docs"]);
    }

    #[test]
    fn renames_do_not_grow_the_names_for_ever() {
        let (mut ix, root, docs) = sample();
        for n in 0..20_000 {
            ix.rename(docs, root, OsStr::new(&format!("docs {n}")));
            ix.settle();
        }
        assert!(ix.names.len() < 200_000, "{}", ix.names.len());
        assert_eq!(names(&ix), ["r/b.txt", "r/docs 19999", "r/docs 19999/a.txt"]);
    }

    #[test]
    fn graft_replaces_a_folder() {
        let (mut ix, root, docs) = sample();
        let mut sub = Index::default();
        let top = sub.add_root(PathBuf::from("ignored"), false);
        let inner = sub.add(top, OsStr::new("inner"), true).unwrap();
        sub.add(inner, OsStr::new("c.txt"), false).unwrap();
        ix.graft(docs, &sub);
        assert_eq!(names(&ix), ["r/b.txt", "r/docs", "r/docs/inner", "r/docs/inner/c.txt"]);
        assert!(ix.flags(root) & ROOT != 0);
    }
}
