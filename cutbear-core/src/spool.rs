//! Local watched spool for print-to-CutBear handoffs.
//!
//! Other design apps can save a supported project or vector file into one
//! directory. The desktop app watches that directory and opens a stable
//! file. This module only resolves the directory and lists supported files;
//! the app owns the readiness timer and moves handled files aside.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Environment override for the watched spool directory.
pub const SPOOL_DIR_ENV: &str = "CUTBEAR_SPOOL";

/// Largest number of spool entries returned by one scan.
pub const MAX_SPOOL_FILES: usize = 256;

/// File kinds accepted from the watched spool.
///
/// Raster images are deliberately omitted: a raster image may have a vector
/// companion beside it, and moving only the image would break that pairing.
pub const SPOOL_EXTENSIONS: &[&str] = &["rpsd", "svg", "pdf", "ai", "dxf", "eps", "ps", "psd"];

/// One stable candidate in the watched spool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpoolFile {
    /// Path of the dropped file.
    pub path: PathBuf,
    /// Size when it was listed, used to detect a partial write.
    pub len: u64,
    /// Modification time when it was listed, when the platform reports one.
    pub modified: Option<SystemTime>,
}

/// The per-user watched spool directory.
///
/// `CUTBEAR_SPOOL` overrides it, then `$XDG_STATE_HOME/cutbear/spool`, then
/// `$HOME/.local/state/cutbear/spool`. A relative override is resolved
/// against the current directory.
pub fn spool_directory() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(SPOOL_DIR_ENV).filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".local").join("state"))
        })?;
    Some(state.join("cutbear").join("spool"))
}

/// Whether `path` has a file kind the spool endpoint accepts.
pub fn is_supported_spool_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            SPOOL_EXTENSIONS
                .iter()
                .any(|supported| extension.eq_ignore_ascii_case(supported))
        })
}

/// Lists regular supported files in `directory`, oldest first.
///
/// Hidden entries, directories, symlinks, and unsupported extensions are
/// skipped. The list stops after [`MAX_SPOOL_FILES`] so a crowded folder
/// cannot monopolize the UI thread.
pub fn scan_spool(directory: &Path) -> Result<Vec<SpoolFile>, String> {
    let entries = std::fs::read_dir(directory)
        .map_err(|error| format!("could not scan spool {}: {error}", directory.display()))?;
    let mut files = Vec::new();
    for entry in entries.flatten() {
        if files.len() >= MAX_SPOOL_FILES {
            break;
        }
        let path = entry.path();
        if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with('.'))
        {
            continue;
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if !file_type.is_file() || !is_supported_spool_file(&path) {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        files.push(SpoolFile {
            path,
            len: metadata.len(),
            modified: metadata.modified().ok(),
        });
    }
    files.sort_by(|a, b| {
        a.modified
            .cmp(&b.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("cutbear-spool-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create spool test directory");
        dir
    }

    #[test]
    fn scanning_keeps_supported_regular_files_only() {
        let dir = temp_dir("scan");
        let svg = dir.join("art.svg");
        std::fs::write(&svg, b"<svg/>").expect("write SVG");
        std::fs::write(dir.join("notes.txt"), b"ignore").expect("write text");
        std::fs::create_dir(dir.join("nested.pdf")).expect("create nested directory");

        let files = scan_spool(&dir).expect("scan the spool");

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, svg);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsupported_extensions_and_hidden_files_are_ignored() {
        let dir = temp_dir("filter");
        std::fs::write(dir.join(".hidden.pdf"), b"ignore").expect("write hidden");
        std::fs::write(dir.join("art.png"), b"ignore").expect("write raster");
        std::fs::write(dir.join("art.PDF"), b"%PDF-1.7").expect("write PDF");

        let files = scan_spool(&dir).expect("scan the spool");

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, dir.join("art.PDF"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_spool_directory_reports_a_scan_error() {
        let dir = temp_dir("missing").join("gone");

        assert!(scan_spool(&dir).is_err());
    }
}
