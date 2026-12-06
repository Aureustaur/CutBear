//! The files the welcome screen offers to reopen.
//!
//! The list lives beside the autosaves in the per-user state directory, so it
//! survives a restart without writing anything next to the artwork itself.

use std::fs;
use std::path::{Path, PathBuf};

/// How many files the welcome screen remembers.
pub(crate) const RECENT_LIMIT: usize = 6;

/// The files opened in CutBear, most recent first.
pub(crate) struct RecentFiles {
    root: PathBuf,
    files: Vec<PathBuf>,
}

impl RecentFiles {
    /// The list from the per-user state directory.
    pub(crate) fn system() -> Self {
        Self::at(crate::autosave::state_root())
    }

    /// The list stored under `root`; the tests use their own directory.
    pub(crate) fn at(root: PathBuf) -> Self {
        let mut recent = Self {
            root: PathBuf::new(),
            files: Vec::new(),
        };
        if root.as_os_str().is_empty() {
            return recent;
        }
        recent.files = read(&root.join(RECENT_FILE));
        recent.root = root;
        recent
    }

    /// A list that never touches the disk, for a test window.
    #[cfg(test)]
    pub(crate) fn disabled() -> Self {
        Self {
            root: PathBuf::new(),
            files: Vec::new(),
        }
    }

    /// The remembered files, most recent first.
    pub(crate) fn files(&self) -> &[PathBuf] {
        &self.files
    }

    /// The remembered files that are still on disk, so an unplugged drive does
    /// not leave an entry that cannot be opened.
    pub(crate) fn existing(&self) -> impl Iterator<Item = &PathBuf> {
        self.files().iter().filter(|path| path.is_file())
    }

    /// Puts `path` at the front of the list and writes the list back.
    pub(crate) fn record(&mut self, path: &Path) -> Result<(), String> {
        if self.root.as_os_str().is_empty() {
            return Ok(());
        }
        // The absolute path still opens when the next launch starts elsewhere.
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.files.retain(|entry| entry != &path);
        self.files.insert(0, path);
        self.files.truncate(RECENT_LIMIT);
        self.save()
    }

    fn save(&self) -> Result<(), String> {
        if self.root.as_os_str().is_empty() {
            return Ok(());
        }
        fs::create_dir_all(&self.root)
            .map_err(|error| format!("could not create the state directory: {error}"))?;
        let mut body = String::new();
        for path in &self.files {
            // A newline in a path would split the entry in two; such a path is
            // so rare that it is simply not remembered.
            let Some(text) = path.to_str().filter(|text| !text.contains('\n')) else {
                continue;
            };
            body.push_str(text);
            body.push('\n');
        }
        fs::write(self.root.join(RECENT_FILE), body)
            .map_err(|error| format!("could not remember recent files: {error}"))
    }
}

const RECENT_FILE: &str = "recent-files.txt";

fn read(path: &Path) -> Vec<PathBuf> {
    let Ok(body) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let path = PathBuf::from(line);
        if !files.contains(&path) {
            files.push(path);
        }
    }
    files.truncate(RECENT_LIMIT);
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(label: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("cutbear-recent-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        root
    }

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().expect("a parent")).expect("create the folder");
        fs::write(path, b"").expect("write the file");
    }

    #[test]
    fn the_most_recent_file_comes_first_without_repeats() {
        let root = temp_root("order");
        let mut recent = RecentFiles::at(root.clone());
        let names = ["one.rpsd", "two.svg", "three.eps", "one.rpsd"];
        for name in names {
            let path = root.join("art").join(name);
            touch(&path);
            recent.record(&path).expect("record");
        }

        let recorded: Vec<&Path> = recent.files().iter().map(PathBuf::as_path).collect();
        assert_eq!(
            recorded,
            [
                root.join("art").join("one.rpsd").as_path(),
                root.join("art").join("three.eps").as_path(),
                root.join("art").join("two.svg").as_path(),
            ]
        );
        // A later launch starts from the same list.
        assert_eq!(
            RecentFiles::at(root.clone()).files(),
            recent.files(),
            "the list is written down"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn the_list_stops_at_six_files() {
        let root = temp_root("limit");
        let mut recent = RecentFiles::at(root.clone());
        for index in 0..RECENT_LIMIT + 3 {
            let path = root.join(format!("art-{index}.svg"));
            touch(&path);
            recent.record(&path).expect("record");
        }

        assert_eq!(recent.files().len(), RECENT_LIMIT);
        assert!(
            recent.files()[0].ends_with(format!("art-{}.svg", RECENT_LIMIT + 2)),
            "the newest file leads"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_file_that_is_gone_is_not_offered() {
        let root = temp_root("gone");
        let mut recent = RecentFiles::at(root.clone());
        let kept = root.join("kept.svg");
        let removed = root.join("removed.svg");
        touch(&kept);
        touch(&removed);
        recent.record(&removed).expect("record");
        recent.record(&kept).expect("record");
        fs::remove_file(&removed).expect("remove");

        let offered: Vec<&Path> = recent.existing().map(PathBuf::as_path).collect();
        assert_eq!(offered, [kept.as_path()]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_disabled_list_never_writes() {
        let root = temp_root("disabled");
        let mut recent = RecentFiles::disabled();
        recent.record(&root.join("art.svg")).expect("no write");
        assert!(recent.files().is_empty());
        assert!(!root.exists());
    }

    #[test]
    fn a_missing_state_directory_is_created() {
        let root = temp_root("create").join("nested");
        let mut recent = RecentFiles::at(root.clone());
        let path = root.join("art.svg");
        touch(&path);
        recent.record(&path).expect("record");

        assert!(root.join(RECENT_FILE).is_file());
        assert_eq!(RecentFiles::at(root.clone()).files(), [path]);
        let _ = fs::remove_dir_all(temp_root("create"));
    }
}
