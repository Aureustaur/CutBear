//! Watched local spool for print-to-CutBear handoffs.
//!
//! The app polls the spool directory a few times per second. A file is only
//! offered after its size and modification time have stayed unchanged for a
//! short interval, so a design app can finish writing before CutBear opens
//! it. Handled files move into `processed` or `failed` beside the spool.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use cutbear_core::{scan_spool, spool_directory};

/// How often the spool directory is listed.
pub(crate) const SCAN_INTERVAL: Duration = Duration::from_millis(500);

/// How long a file must keep the same size and modification time.
const STABLE_FOR: Duration = Duration::from_millis(750);

/// A watched local spool directory.
pub(crate) struct SpoolWatcher {
    directory: Option<PathBuf>,
    last_scan: Option<Instant>,
    pending: HashMap<PathBuf, PendingFile>,
    error: Option<String>,
}

struct PendingFile {
    len: u64,
    modified: Option<SystemTime>,
    since: Instant,
}

impl SpoolWatcher {
    /// Watches the per-user spool directory and creates it when possible.
    pub(crate) fn system() -> Self {
        Self::new(spool_directory())
    }

    /// Watches a specific directory, or does nothing when `None`.
    pub(crate) fn new(directory: Option<PathBuf>) -> Self {
        let mut error = None;
        if let Some(directory) = &directory
            && let Err(scan_error) = std::fs::create_dir_all(directory)
        {
            error = Some(format!(
                "Could not create the spool folder {}: {scan_error}",
                directory.display()
            ));
        }
        Self {
            directory,
            last_scan: None,
            pending: HashMap::new(),
            error,
        }
    }

    /// The watched directory, if one is configured.
    pub(crate) fn directory(&self) -> Option<&Path> {
        self.directory.as_deref()
    }

    /// Returns a newly reported spool problem, if any.
    pub(crate) fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }

    /// Returns one stable file, or `None` while waiting.
    pub(crate) fn poll(&mut self, now: Instant) -> Option<PathBuf> {
        let directory = self.directory.clone()?;
        if self
            .last_scan
            .is_some_and(|last| now.saturating_duration_since(last) < SCAN_INTERVAL)
        {
            return None;
        }
        self.last_scan = Some(now);

        let files = match scan_spool(&directory) {
            Ok(files) => files,
            Err(error) => {
                self.error = Some(error);
                return None;
            }
        };
        let present = files
            .iter()
            .map(|file| file.path.clone())
            .collect::<std::collections::HashSet<_>>();
        self.pending.retain(|path, _| present.contains(path));

        for file in files {
            let Some(pending) = self.pending.get_mut(&file.path) else {
                self.pending.insert(
                    file.path.clone(),
                    PendingFile {
                        len: file.len,
                        modified: file.modified,
                        since: now,
                    },
                );
                continue;
            };
            if pending.len != file.len || pending.modified != file.modified {
                pending.len = file.len;
                pending.modified = file.modified;
                pending.since = now;
                continue;
            }
            if now.saturating_duration_since(pending.since) < STABLE_FOR {
                continue;
            }
            self.pending.remove(&file.path);
            return Some(file.path);
        }
        None
    }

    /// Keeps a reported file waiting, for example while the project is dirty.
    pub(crate) fn defer(&mut self, path: PathBuf, now: Instant) {
        let metadata = match std::fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => return,
        };
        self.pending.insert(
            path,
            PendingFile {
                len: metadata.len(),
                modified: metadata.modified().ok(),
                since: now,
            },
        );
    }

    /// Moves a handled file into `processed` or `failed` and returns its path.
    pub(crate) fn finish(&self, path: &Path, success: bool) -> Result<PathBuf, String> {
        let directory = self
            .directory
            .as_ref()
            .ok_or("the spool folder is not configured")?;
        let target = directory.join(if success { "processed" } else { "failed" });
        std::fs::create_dir_all(&target)
            .map_err(|error| format!("could not create {}: {error}", target.display()))?;
        let destination = unique_destination(&target, path);
        if let Err(rename_error) = std::fs::rename(path, &destination) {
            std::fs::copy(path, &destination).map_err(|copy_error| {
                format!(
                    "could not move {}: {rename_error}; copy failed: {copy_error}",
                    path.display()
                )
            })?;
            std::fs::remove_file(path)
                .map_err(|error| format!("could not remove {}: {error}", path.display()))?;
        }
        Ok(destination)
    }
}

fn unique_destination(directory: &Path, source: &Path) -> PathBuf {
    let name = source.file_name().map_or_else(
        || "spooled".to_string(),
        |name| name.to_string_lossy().to_string(),
    );
    let mut destination = directory.join(&name);
    if !destination.exists() {
        return destination;
    }
    let stem = source.file_stem().map_or_else(
        || "spooled".to_string(),
        |stem| stem.to_string_lossy().to_string(),
    );
    let extension = source.extension().map_or_else(String::new, |extension| {
        format!(".{}", extension.to_string_lossy())
    });
    for sequence in 1..1_000 {
        destination = directory.join(format!("{stem}-{sequence}{extension}"));
        if !destination.exists() {
            break;
        }
    }
    destination
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cutbear-spool-watch-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create spool test directory");
        dir
    }

    #[test]
    fn a_file_is_claimed_only_after_its_size_stays_stable() {
        let dir = temp_dir("stable");
        let path = dir.join("art.svg");
        std::fs::write(&path, b"<svg/>").expect("write SVG");
        let mut watcher = SpoolWatcher::new(Some(dir.clone()));
        let start = Instant::now();

        assert_eq!(watcher.poll(start), None);
        std::fs::write(&path, b"<svg width='10' height='10'/>").expect("finish writing");
        assert_eq!(watcher.poll(start + Duration::from_millis(600)), None);
        assert_eq!(
            watcher.poll(start + Duration::from_millis(2_000)),
            Some(path.clone())
        );

        let moved = watcher.finish(&path, true).expect("move the handled file");
        assert!(moved.exists());
        assert!(!path.exists());
        assert_eq!(
            moved.parent().and_then(Path::file_name),
            Some("processed".as_ref())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deferring_a_file_restarts_its_stability_timer() {
        let dir = temp_dir("defer");
        let path = dir.join("art.pdf");
        std::fs::write(&path, b"%PDF-1.7").expect("write PDF");
        let mut watcher = SpoolWatcher::new(Some(dir.clone()));
        let start = Instant::now();
        assert_eq!(watcher.poll(start), None);

        watcher.defer(path.clone(), start + Duration::from_millis(900));

        assert_eq!(watcher.poll(start + Duration::from_millis(1_000)), None);
        assert_eq!(
            watcher.poll(start + Duration::from_millis(2_000)),
            Some(path)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finish_moves_a_failed_file_into_failed() {
        let dir = temp_dir("failed");
        let path = dir.join("broken.svg");
        std::fs::write(&path, b"<svg>").expect("write broken SVG");
        let watcher = SpoolWatcher::new(Some(dir.clone()));

        let moved = watcher.finish(&path, false).expect("move the failed file");

        assert!(moved.exists());
        assert_eq!(
            moved.parent().and_then(Path::file_name),
            Some("failed".as_ref())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
