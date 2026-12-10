//! What is never indexed: noisy folders by name, plus whole paths (the temp folder and the user's own list).

use std::path::{MAIN_SEPARATOR, Path};

const NAMES: [&str; 4] = ["node_modules", ".git", "target", "$recycle.bin"];

#[derive(Clone, Default)]
pub struct Exclusions {
    /// Lowercase, ending in a separator.
    paths: Vec<String>,
}

fn key(path: &Path) -> String {
    let mut s = path.to_string_lossy().to_lowercase().replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR);
    if !s.ends_with(MAIN_SEPARATOR) {
        s.push(MAIN_SEPARATOR);
    }
    s
}

impl Exclusions {
    pub fn new(paths: impl IntoIterator<Item = impl AsRef<Path>>) -> Exclusions {
        Exclusions { paths: paths.into_iter().map(|p| p.as_ref().to_owned()).filter(|p| p.is_absolute() || p.has_root()).map(|p| key(&p)).collect() }
    }

    /// A folder name that is skipped wherever it is below a root.
    pub fn name(name: &std::ffi::OsStr) -> bool {
        NAMES.iter().any(|n| name.eq_ignore_ascii_case(n))
    }

    /// `path` is an excluded folder or lies inside one.
    pub fn path(&self, path: &Path) -> bool {
        if self.paths.is_empty() {
            return false;
        }
        let k = key(path);
        self.paths.iter().any(|p| k.starts_with(p.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn noisy_names_and_listed_paths() {
        for n in ["node_modules", ".GIT", "Target", "$Recycle.Bin"] {
            assert!(Exclusions::name(OsStr::new(n)), "{n}");
        }
        assert!(!Exclusions::name(OsStr::new("targets")));
        let e = Exclusions::new(["/home/x/Temp", "relative"]);
        assert!(e.path(Path::new("/home/x/temp")));
        assert!(e.path(Path::new("/home/x/Temp/deep/file")));
        assert!(!e.path(Path::new("/home/x/Template")));
        assert!(!e.path(Path::new("/home/x")));
        assert!(!e.path(Path::new("relative/file")));
    }
}
