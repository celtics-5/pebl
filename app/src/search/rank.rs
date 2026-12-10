//! Matching a query against the index: accents folded, a character pre-filter, nucleo's fuzzy score, the best 25.

use super::{
    TOP,
    index::{APP, Index},
};
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{AtomKind, CaseMatching, Normalization, Pattern},
};

/// U+00C0..=U+00FF and U+0100..=U+017F without their accents ('.' = leave as it is).
const LATIN1: &[u8; 64] = b"AAAAAAACEEEEIIIIDNOOOOO.OUUUUY.saaaaaaaceeeeiiiidnooooo.ouuuuy.y";
const LATIN_A: &[u8; 128] = b"AaAaAaCcCcCcCcDdDdEeEeEeEeEeGgGgGgGgHhHhIiIiIiIiIi..JjKkkLlLlLlLlLlNnNnNnnNnOoOoOoOoRrRrRrSsSsSsSsTtTtTtUuUuUuUuUuUuWwYyYZzZzZzs";

/// A character as matching sees it: Latin letters lose their accents (case kept); combining marks are dropped.
pub fn fold(c: char) -> Option<char> {
    let plain = |b: u8| if b == b'.' { c } else { b as char };
    Some(match c as u32 {
        0xc0..=0xff => plain(LATIN1[c as usize - 0xc0]),
        0x100..=0x17f => plain(LATIN_A[c as usize - 0x100]),
        0x218 => 'S',
        0x219 => 's',
        0x21a => 'T',
        0x21b => 't',
        0x300..=0x36f => return None,
        _ => c,
    })
}

/// One bit per letter, one for digits, a few for separators, one for everything else.
pub fn mask(text: &str) -> u32 {
    text.chars().filter_map(fold).fold(0, |m, c| {
        m | 1 << match c {
            'a'..='z' => c as u32 - 'a' as u32,
            'A'..='Z' => c as u32 - 'A' as u32,
            '0'..='9' => 26,
            '.' => 27,
            '_' => 28,
            '-' => 29,
            ' ' => 30,
            _ => 31,
        }
    })
}

/// Past this many names to look at, the scan is split across short-lived threads.
const PARALLEL: usize = 150_000;
/// Above this many matches the list is not kept for narrowing: it would hold MBs for little gain on a broad query.
const NARROW_MAX: usize = 200_000;

/// One ranked match: higher scores first, then shorter names.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Match {
    pub score: u32,
    pub length: u16,
    pub id: u32,
}

impl Match {
    /// Sorts best first.
    pub fn order(&self) -> (std::cmp::Reverse<u32>, u16, u32) {
        (std::cmp::Reverse(self.score), self.length, self.id)
    }
}

/// Keeps the best `TOP` of `top`, in order.
fn offer(top: &mut Vec<Match>, m: Match) {
    if top.len() == TOP && top.last().is_some_and(|worst| worst.order() <= m.order()) {
        return;
    }
    let at = top.partition_point(|t| t.order() < m.order());
    top.insert(at, m);
    top.truncate(TOP);
}

/// One thread's matcher and scratch.
struct Worker {
    matcher: Matcher,
    buffer: Vec<char>,
}

impl Default for Worker {
    fn default() -> Self {
        Worker { matcher: Matcher::new(Config::DEFAULT), buffer: Vec::new() }
    }
}

impl Worker {
    /// All matches and the best of them among `count` candidates; `None` if `stale` said to stop.
    fn scan(&mut self, index: &Index, pattern: &Pattern, wanted: u32, candidates: impl Iterator<Item = u32>, stale: &impl Fn() -> bool) -> Option<(Vec<u32>, Vec<Match>)> {
        let mut matches = Vec::new();
        let mut top = Vec::with_capacity(TOP + 1);
        for (k, id) in candidates.enumerate() {
            if k % 4096 == 0 && stale() {
                return None;
            }
            if !index.searchable(id) || index.mask(id) & wanted != wanted {
                continue;
            }
            let name = index.name(id);
            let haystack = if name.is_ascii() {
                Utf32Str::Ascii(name)
            } else {
                self.buffer.clear();
                self.buffer.extend(String::from_utf8_lossy(name).chars().filter_map(fold));
                Utf32Str::Unicode(&self.buffer)
            };
            let Some(mut score) = pattern.score(haystack, &mut self.matcher) else { continue };
            matches.push(id);
            if index.flags(id) & APP != 0 && is_shortcut(name) {
                score += 24;
            }
            offer(&mut top, Match { score, length: name.len() as u16, id });
        }
        Some((matches, top))
    }
}

struct Narrow {
    query: String,
    version: u64,
    matches: Vec<u32>,
}

/// The matcher and what the last query matched (while the query only grows, only those are looked at again).
#[derive(Default)]
pub struct Searcher {
    worker: Worker,
    last: Option<Narrow>,
}

impl Searcher {
    /// The best matches, best first. `None` if `stale` said to stop.
    pub fn search(&mut self, index: &Index, query: &str, stale: impl Fn() -> bool + Sync) -> Option<Vec<Match>> {
        let query: String = query.trim().chars().filter_map(fold).collect::<String>().to_lowercase();
        let pattern = Pattern::new(&query, CaseMatching::Ignore, Normalization::Never, AtomKind::Fuzzy);
        if pattern.atoms.is_empty() {
            self.last = None;
            return Some(Vec::new());
        }
        let wanted = query.split_whitespace().fold(0, |m, w| m | mask(w));
        let narrow = self.last.as_ref().filter(|n| n.version == index.version && query.starts_with(&n.query));
        let count = narrow.map_or(index.len(), |n| n.matches.len());
        let candidate = |k: usize| narrow.map_or(k as u32, |n| n.matches[k]);
        let threads = if count < PARALLEL { 1 } else { std::thread::available_parallelism().map_or(1, |n| n.get().min(8)) };
        let (matches, top) = if threads == 1 {
            self.worker.scan(index, &pattern, wanted, (0..count).map(candidate), &stale)?
        } else {
            let step = count.div_ceil(threads);
            let part = |worker: &mut Worker, t: usize| worker.scan(index, &pattern, wanted, ((t * step).min(count)..((t + 1) * step).min(count)).map(&candidate), &stale);
            // Threads for this query only: none stays behind. The first chunk runs here, on the kept worker.
            let parts: Vec<_> = std::thread::scope(|scope| {
                let part = &part;
                let spawned: Vec<_> = (1..threads).map(|t| scope.spawn(move || part(&mut Worker::default(), t))).collect();
                let first = part(&mut self.worker, 0);
                std::iter::once(first).chain(spawned.into_iter().map(|h| h.join().ok().flatten())).collect()
            });
            let (mut matches, mut top) = (Vec::new(), Vec::with_capacity(TOP + 1));
            for part in parts {
                let (m, best) = part?;
                matches.extend(m);
                best.into_iter().for_each(|b| offer(&mut top, b));
            }
            (matches, top)
        };
        self.last = (matches.len() <= NARROW_MAX).then(|| Narrow { query, version: index.version, matches });
        Some(top)
    }

    /// Drops the remembered matches (the panel closed).
    pub fn forget(&mut self) {
        self.last = None;
    }
}

/// A Start Menu entry (`.lnk` / `.url`).
pub fn is_shortcut(name: &[u8]) -> bool {
    name.len() > 4 && (name[name.len() - 4..].eq_ignore_ascii_case(b".lnk") || name[name.len() - 4..].eq_ignore_ascii_case(b".url"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsStr, path::PathBuf};

    fn index(files: &[&str], apps: &[&str]) -> Index {
        let mut ix = Index::default();
        let a = ix.add_root(PathBuf::from("files"), false);
        for f in files {
            ix.add(a, OsStr::new(f), false);
        }
        let b = ix.add_root(PathBuf::from("menu"), true);
        for f in apps {
            ix.add(b, OsStr::new(f), false);
        }
        ix
    }

    fn found(s: &mut Searcher, ix: &Index, q: &str) -> Vec<String> {
        s.search(ix, q, || false).unwrap().iter().map(|m| String::from_utf8_lossy(ix.name(m.id)).into_owned()).collect()
    }

    #[test]
    fn ranks_prefixes_apps_and_short_names_first() {
        let ix = index(&["pebl-budget notes.txt", "pebl-notepad guide.pdf", "a_n_o_t_e.bin"], &["Notepad.lnk"]);
        let mut s = Searcher::default();
        let hits = found(&mut s, &ix, "note");
        assert_eq!(hits[0], "Notepad.lnk", "{hits:?}");
        assert_eq!(hits.last().unwrap(), "a_n_o_t_e.bin", "{hits:?}");
        assert!(found(&mut s, &ix, "zzz").is_empty());
        assert!(found(&mut s, &ix, "  ").is_empty());
    }

    #[test]
    fn accents_fold_both_ways() {
        assert_eq!((LATIN1.len(), LATIN_A.len()), (64, 128));
        let ix = index(&["\u{219}edin\u{21b}\u{103}.pdf", "\u{15e}edin\u{163}\u{103} 2.docx", "R\u{e9}sum\u{e9}.pdf", "\u{dc}bersicht.txt", "plain.txt"], &[]);
        let mut s = Searcher::default();
        assert_eq!(found(&mut s, &ix, "sedinta").len(), 2);
        assert_eq!(found(&mut s, &ix, "\u{219}edin").len(), 2);
        assert_eq!(found(&mut s, &ix, "resume").len(), 1);
        assert_eq!(found(&mut s, &ix, "uber").len(), 1);
    }

    #[test]
    fn narrowing_matches_a_fresh_search_and_follows_edits() {
        let mut ix = index(&["report one.txt", "repair.txt", "photo.png"], &[]);
        let mut s = Searcher::default();
        assert_eq!(found(&mut s, &ix, "rep").len(), 2);
        assert_eq!(found(&mut s, &ix, "repo"), found(&mut Searcher::default(), &ix, "repo"));
        assert_eq!(found(&mut s, &ix, "rep").len(), 2, "a shorter query looks at everything again");
        ix.add(0, OsStr::new("replay.mp4"), false);
        assert_eq!(found(&mut s, &ix, "rep").len(), 3);
        assert_eq!(found(&mut s, &ix, "rep one").len(), 1);
    }

    #[test]
    fn threads_give_the_same_answer() {
        let names: Vec<String> = (0..PARALLEL + 500).map(|n| format!("item {n}.txt")).collect();
        let ix = index(&names.iter().map(String::as_str).collect::<Vec<_>>(), &[]);
        let mut s = Searcher::default();
        let mut one = Worker::default();
        for q in ["item 1500", "item 15001"] {
            let pattern = Pattern::new(q, CaseMatching::Ignore, Normalization::Never, AtomKind::Fuzzy);
            let (matches, top) = one.scan(&ix, &pattern, 0, 0..ix.len() as u32, &|| false).unwrap();
            assert_eq!(s.search(&ix, q, || false).unwrap(), top, "{q}");
            assert_eq!(s.last.as_ref().unwrap().matches, matches);
        }
        assert!(s.search(&ix, "item", || true).is_none());
    }

    #[test]
    fn keeps_the_best_25_and_stops_when_stale() {
        let names: Vec<String> = (0..100).map(|n| format!("item {n:03}.txt")).collect();
        let ix = index(&names.iter().map(String::as_str).collect::<Vec<_>>(), &[]);
        let mut s = Searcher::default();
        assert_eq!(found(&mut s, &ix, "item").len(), TOP);
        assert_eq!(found(&mut s, &ix, "item 099")[0], "item 099.txt");
        assert!(s.search(&ix, "item", || true).is_none());
    }
}
