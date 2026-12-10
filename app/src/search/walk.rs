//! Walking a folder into an index of its own (one thread; the caller makes it a short-lived one).

use super::{exclude::Exclusions, index::Index};
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

/// Hidden system files (desktop.ini, Thumbs.db and the like) are left out.
pub fn skipped(meta: &fs::Metadata) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        const HIDDEN_SYSTEM: u32 = 2 | 4;
        meta.file_attributes() & HIDDEN_SYSTEM == HIDDEN_SYSTEM
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = meta;
        false
    }
}

/// Everything under `root` (its first entry is the root itself). Unreadable folders are skipped; links and junctions are
/// listed but not followed. `None` if the root cannot be read or `stop` said to give up. `seen` counts for progress.
pub fn walk(root: &Path, app: bool, exclusions: &Exclusions, seen: &AtomicUsize, stop: &dyn Fn() -> bool) -> Option<Index> {
    let first = fs::read_dir(root).ok()?;
    let mut index = Index::default();
    let top = index.add_root(root.to_owned(), app);
    let mut stack = Vec::new();
    let mut next = Some((first, top, root.to_owned()));
    while let Some((entries, parent, dir)) = next {
        if stop() {
            return None;
        }
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if skipped(&meta) {
                continue;
            }
            let name = entry.file_name();
            // `metadata` describes a link itself, so a junction is not a folder here.
            let is_dir = meta.is_dir();
            let path = is_dir.then(|| dir.join(&name));
            if path.as_ref().is_some_and(|p| Exclusions::name(&name) || exclusions.path(p)) {
                continue;
            }
            let Some(id) = index.add(parent, &name, is_dir) else { break };
            seen.fetch_add(1, Relaxed);
            if let Some(path) = path {
                stack.push((path, id));
            }
        }
        next = None;
        while let Some((path, id)) = stack.pop() {
            if let Ok(entries) = fs::read_dir(&path) {
                next = Some((entries, id, path));
                break;
            }
        }
    }
    index.shrink();
    Some(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_noisy_and_excluded_folders() {
        let root = std::env::temp_dir().join(format!("pebl-walk-test-{}", std::process::id()));
        for d in ["keep/inner", "node_modules/x", ".git", "target", "mine"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in ["keep/inner/a.txt", "node_modules/x/b.txt", "target/c.txt", "mine/d.txt", "e.txt"] {
            fs::write(root.join(f), b"").unwrap();
        }
        let seen = AtomicUsize::new(0);
        let ix = walk(&root, false, &Exclusions::new([root.join("mine")]), &seen, &|| false).unwrap();
        let mut got: Vec<String> = (0..ix.len() as u32)
            .filter(|&i| ix.searchable(i))
            .map(|i| ix.path(i).unwrap().strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        got.sort();
        assert_eq!(got, ["e.txt", "keep", "keep/inner", "keep/inner/a.txt"]);
        assert_eq!(seen.load(Relaxed), 4);
        assert!(walk(&root.join("missing"), false, &Exclusions::default(), &seen, &|| false).is_none());
        assert!(walk(&root, false, &Exclusions::default(), &seen, &|| true).is_none());
        fs::remove_dir_all(&root).ok();
    }
}
