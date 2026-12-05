//! Crash-recovery autosaves for open projects.
//!
//! Snapshots use the same lossless `.rpsd` format as a normal project, so an
//! autosave keeps every layer and is read back by the existing importer. The
//! snapshot sits beside a small source-path file; after a clean shutdown both are
//! removed, while a crash leaves them for the next launch.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use editor_core::{CanvasDoc, load_rpsd_file, save_rpsd_file};

const SNAPSHOT_FILE: &str = "recovery.rpsd";
const SNAPSHOT_TEMP_FILE: &str = "recovery.rpsd.tmp";
const SOURCE_FILE: &str = "source.path";
const SOURCE_TEMP_FILE: &str = "source.path.tmp";
const CORRUPT_FILE: &str = "recovery.rpsd.corrupt";
/// Delay between edits and the next recovery write.
pub(crate) const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(2);

/// A recovered project and the file it was opened from, if any.
#[derive(Clone, Debug)]
pub(crate) struct RecoverySnapshot {
    pub doc: CanvasDoc,
    pub source_path: Option<PathBuf>,
}

/// The on-disk autosave location.
#[derive(Clone, Debug)]
pub(crate) struct RecoveryStore {
    root: PathBuf,
}

impl RecoveryStore {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// The per-user state directory, honouring `XDG_STATE_HOME`.
    pub(crate) fn system() -> Self {
        let state = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .map(|home| home.join(".local").join("state"))
            })
            .unwrap_or_else(std::env::temp_dir);
        Self::new(state.join("cutbear").join("autosave"))
    }

    fn snapshot_path(&self) -> PathBuf {
        self.root.join(SNAPSHOT_FILE)
    }

    fn source_path(&self) -> PathBuf {
        self.root.join(SOURCE_FILE)
    }

    /// Writes a snapshot atomically enough that a crash never leaves a partial
    /// archive under the recovery name. The temporary file is synced before the
    /// rename, and the directory is synced after it where the platform supports
    /// opening a directory as a file.
    pub(crate) fn save(&self, doc: &CanvasDoc, source: Option<&Path>) -> Result<(), String> {
        fs::create_dir_all(&self.root)
            .map_err(|error| format!("failed to create autosave directory: {error}"))?;
        let snapshot = self.snapshot_path();
        let pending = self.root.join(SNAPSHOT_TEMP_FILE);
        let result = (|| -> Result<(), String> {
            save_rpsd_file(doc, &pending)?;
            sync_file(&pending)?;
            fs::rename(&pending, &snapshot)
                .map_err(|error| format!("failed to finish autosave: {error}"))?;
            sync_parent(&snapshot)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&pending);
        }
        result?;

        let source_file = self.source_path();
        if let Some(source) = source {
            write_atomic(&source_file, source.to_string_lossy().as_bytes())?;
        } else {
            remove_if_exists(&source_file)?;
            sync_parent(&source_file)?;
        }
        Ok(())
    }

    /// Reads the last snapshot, if one survived a crash. A corrupt snapshot is
    /// moved aside so it is kept for diagnosis but cannot block every launch.
    pub(crate) fn load(&self) -> Result<Option<RecoverySnapshot>, String> {
        self.cleanup_temps();
        let snapshot = self.snapshot_path();
        if !snapshot.is_file() {
            let _ = remove_if_exists(&self.source_path());
            return Ok(None);
        }
        let doc = match load_rpsd_file(&snapshot) {
            Ok(doc) => doc,
            Err(_) => {
                let _ = self.quarantine_corrupt();
                let _ = remove_if_exists(&self.source_path());
                return Ok(None);
            }
        };
        let source_path = fs::read_to_string(self.source_path())
            .ok()
            .map(|path| PathBuf::from(path.trim()))
            .filter(|path| !path.as_os_str().is_empty());
        Ok(Some(RecoverySnapshot { doc, source_path }))
    }

    /// Removes recovery state after a clean shutdown.
    pub(crate) fn clear(&self) -> Result<(), String> {
        for path in [
            self.snapshot_path(),
            self.source_path(),
            self.root.join(CORRUPT_FILE),
            self.root.join(SNAPSHOT_TEMP_FILE),
            self.root.join(SOURCE_TEMP_FILE),
        ] {
            remove_if_exists(&path)?;
        }
        sync_parent(&self.snapshot_path())?;
        Ok(())
    }

    fn cleanup_temps(&self) {
        let _ = remove_if_exists(&self.root.join(SNAPSHOT_TEMP_FILE));
        let _ = remove_if_exists(&self.root.join(SOURCE_TEMP_FILE));
    }

    fn quarantine_corrupt(&self) -> Result<(), String> {
        let corrupt = self.root.join(CORRUPT_FILE);
        remove_if_exists(&corrupt)?;
        fs::rename(self.snapshot_path(), &corrupt)
            .map_err(|error| format!("failed to quarantine autosave: {error}"))?;
        sync_parent(&corrupt)
    }
}

fn remove_if_exists(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("failed to remove {}: {error}", path.display())),
    }
}

fn sync_file(path: &Path) -> Result<(), String> {
    fs::File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(|error| format!("failed to sync {}: {error}", path.display()))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let Some(name) = path.file_name() else {
        return Err(format!(
            "cannot write a temporary file for {}",
            path.display()
        ));
    };
    let pending = path.with_file_name(format!("{}.tmp", name.to_string_lossy()));
    let result = (|| -> Result<(), String> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&pending)
            .map_err(|error| format!("failed to write {}: {error}", pending.display()))?;
        file.write_all(bytes)
            .map_err(|error| format!("failed to write {}: {error}", pending.display()))?;
        file.sync_all()
            .map_err(|error| format!("failed to sync {}: {error}", pending.display()))?;
        drop(file);
        fs::rename(&pending, path)
            .map_err(|error| format!("failed to finish {}: {error}", path.display()))?;
        sync_parent(path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&pending);
    }
    result
}

#[cfg(unix)]
fn sync_parent(path: &Path) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    match fs::File::open(parent) {
        Ok(directory) => directory
            .sync_all()
            .map_err(|error| format!("failed to sync {}: {error}", parent.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => Ok(()),
        Err(error) => Err(format!("failed to open {}: {error}", parent.display())),
    }
}

#[cfg(not(unix))]
fn sync_parent(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Autosave timing around the document's native history save point.
pub(crate) struct AutosaveState {
    store: Option<RecoveryStore>,
    interval: Duration,
    last_attempt: Instant,
}

impl AutosaveState {
    pub(crate) fn system() -> Self {
        Self::with_store(RecoveryStore::system(), AUTOSAVE_INTERVAL)
    }

    /// A state that never touches the filesystem, used by UI tests.
    #[cfg(test)]
    pub(crate) fn disabled() -> Self {
        Self {
            store: None,
            interval: AUTOSAVE_INTERVAL,
            last_attempt: Instant::now(),
        }
    }

    pub(crate) fn with_store(store: RecoveryStore, interval: Duration) -> Self {
        Self {
            store: Some(store),
            interval,
            last_attempt: Instant::now()
                .checked_sub(interval)
                .unwrap_or_else(Instant::now),
        }
    }

    /// A project just opened from disk has no pending changes.
    pub(crate) fn begin_saved(&mut self, doc: &mut CanvasDoc) {
        self.discard_recovery();
        doc.history.mark_saved();
        self.last_attempt = Instant::now();
    }

    /// A blank project has never been written to disk, so it starts dirty.
    pub(crate) fn begin_new(&mut self, _doc: &CanvasDoc) {
        self.discard_recovery();
        self.last_attempt = Instant::now();
    }

    /// Forgets a snapshot from a different project.
    pub(crate) fn discard_recovery(&mut self) {
        if let Some(store) = &self.store {
            let _ = store.clear();
        }
    }

    /// A restored crash snapshot needs another autosave before it is safe.
    pub(crate) fn begin_recovered(&mut self) {
        self.last_attempt = Instant::now()
            .checked_sub(self.interval)
            .unwrap_or_else(Instant::now);
    }

    pub(crate) fn is_dirty(&self, doc: &CanvasDoc) -> bool {
        doc.history.is_modified()
    }

    pub(crate) fn load_recovery(&self) -> Result<Option<RecoverySnapshot>, String> {
        match &self.store {
            Some(store) => store.load(),
            None => Ok(None),
        }
    }

    /// Saves immediately and clears the document's native modified flag.
    pub(crate) fn save_now(
        &mut self,
        doc: &mut CanvasDoc,
        source: Option<&Path>,
    ) -> Result<(), String> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        self.last_attempt = Instant::now();
        store.save(doc, source)?;
        doc.history.mark_saved();
        Ok(())
    }

    /// Saves at most once per interval when the document changed.
    pub(crate) fn poll(
        &mut self,
        doc: &mut CanvasDoc,
        source: Option<&Path>,
    ) -> Option<Result<(), String>> {
        if self.store.is_none() || !self.is_dirty(doc) {
            return None;
        }
        if self.last_attempt.elapsed() < self.interval {
            return None;
        }
        Some(self.save_now(doc, source))
    }

    /// Drops recovery state when the application exits normally.
    pub(crate) fn shutdown(&mut self) {
        if let Some(store) = &self.store {
            let _ = store.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("cutbear-autosave-{label}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn document(name: &str) -> CanvasDoc {
        let mut doc = CanvasDoc::new_blank(name, 48, 32, None);
        doc.dpi = 25.4;
        doc
    }

    fn state(root: &Path) -> AutosaveState {
        AutosaveState::with_store(RecoveryStore::new(root.to_path_buf()), Duration::ZERO)
    }

    #[test]
    fn opening_an_unchanged_project_has_no_dirty_marker() {
        let temp = TempDir::new("clean-open");
        let mut autosave = state(&temp.path);
        let mut doc = document("Opened project");
        autosave.begin_saved(&mut doc);

        assert!(!autosave.is_dirty(&doc));
    }

    #[test]
    fn editing_an_open_project_sets_the_dirty_marker() {
        let temp = TempDir::new("dirty-edit");
        let mut autosave = state(&temp.path);
        let mut doc = document("Opened project");
        autosave.begin_saved(&mut doc);
        assert!(!autosave.is_dirty(&doc));

        let active = doc.active_layer_id;
        assert!(doc.duplicate_layer(active).is_some());
        assert!(autosave.is_dirty(&doc));
    }

    #[test]
    fn save_writes_a_recoverable_snapshot_and_clears_the_marker() {
        let temp = TempDir::new("save");
        let mut autosave = state(&temp.path);
        let source = temp.path.join("source.rpsd");
        let mut doc = document("Autosave project");
        autosave.begin_new(&doc);

        doc.name = "Edited project".to_string();
        assert!(autosave.is_dirty(&doc));
        autosave
            .save_now(&mut doc, Some(&source))
            .expect("save autosave snapshot");

        assert!(!autosave.is_dirty(&doc));
        let snapshot = RecoveryStore::new(temp.path.clone())
            .load()
            .expect("read autosave")
            .expect("autosave exists");
        assert_eq!(snapshot.doc.name, "Edited project");
        assert_eq!(snapshot.source_path.as_deref(), Some(source.as_path()));
    }

    #[test]
    fn recovery_reads_the_latest_snapshot_and_source_path() {
        let temp = TempDir::new("recovery");
        let mut autosave = state(&temp.path);
        let mut doc = document("First");
        autosave.begin_new(&doc);
        autosave
            .save_now(&mut doc, Some(&temp.path.join("first.rpsd")))
            .expect("first autosave");

        doc.name = "Second".to_string();
        autosave
            .save_now(&mut doc, Some(&temp.path.join("second.rpsd")))
            .expect("second autosave");

        let snapshot = autosave
            .load_recovery()
            .expect("read recovery")
            .expect("recovery exists");
        assert_eq!(snapshot.doc.name, "Second");
        assert_eq!(
            snapshot.source_path.as_deref(),
            Some(temp.path.join("second.rpsd").as_path())
        );
    }

    #[test]
    fn shutdown_removes_the_snapshot() {
        let temp = TempDir::new("shutdown");
        let mut autosave = state(&temp.path);
        let mut doc = document("Closing project");
        autosave.begin_new(&doc);
        autosave
            .save_now(&mut doc, Some(&temp.path.join("closing.rpsd")))
            .expect("save before shutdown");

        autosave.shutdown();

        assert!(
            autosave
                .load_recovery()
                .expect("read after shutdown")
                .is_none()
        );
        assert!(!temp.path.join(SNAPSHOT_FILE).exists());
        assert!(!temp.path.join(SOURCE_FILE).exists());
    }

    #[test]
    fn atomic_save_leaves_no_temp_files() {
        let temp = TempDir::new("atomic-save");
        let store = RecoveryStore::new(temp.path.clone());
        let doc = document("Atomic project");
        let source = temp.path.join("atomic.rpsd");

        store
            .save(&doc, Some(&source))
            .expect("save autosave snapshot");

        assert!(temp.path.join(SNAPSHOT_FILE).is_file());
        assert!(temp.path.join(SOURCE_FILE).is_file());
        assert!(!temp.path.join(SNAPSHOT_TEMP_FILE).exists());
        assert!(!temp.path.join(SOURCE_TEMP_FILE).exists());
    }

    #[test]
    fn corrupt_snapshot_is_quarantined_and_ignored() {
        let temp = TempDir::new("corrupt");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        fs::write(temp.path.join(SNAPSHOT_FILE), b"not an rpsd archive")
            .expect("write corrupt snapshot");
        fs::write(temp.path.join(SOURCE_FILE), b"/tmp/original.rpsd")
            .expect("write stale source path");
        let store = RecoveryStore::new(temp.path.clone());

        assert!(
            store
                .load()
                .expect("corrupt snapshot should not block startup")
                .is_none()
        );
        assert!(temp.path.join(CORRUPT_FILE).is_file());
        assert!(!temp.path.join(SNAPSHOT_FILE).exists());
        assert!(!temp.path.join(SOURCE_FILE).exists());
    }

    #[test]
    fn saving_without_a_source_removes_the_source_file() {
        let temp = TempDir::new("source-cleanup");
        let store = RecoveryStore::new(temp.path.clone());
        let doc = document("Source cleanup");

        store
            .save(&doc, Some(&temp.path.join("original.rpsd")))
            .expect("save with source");
        assert!(temp.path.join(SOURCE_FILE).is_file());

        store.save(&doc, None).expect("save without source");
        assert!(!temp.path.join(SOURCE_FILE).exists());
        assert!(!temp.path.join(SOURCE_TEMP_FILE).exists());
        assert!(temp.path.join(SNAPSHOT_FILE).is_file());
    }

    #[test]
    fn load_cleans_stale_temp_files() {
        let temp = TempDir::new("stale-temps");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        fs::write(temp.path.join(SNAPSHOT_TEMP_FILE), b"partial")
            .expect("write stale snapshot temp");
        fs::write(temp.path.join(SOURCE_TEMP_FILE), b"partial").expect("write stale source temp");
        let store = RecoveryStore::new(temp.path.clone());

        assert!(store.load().expect("load without snapshot").is_none());
        assert!(!temp.path.join(SNAPSHOT_TEMP_FILE).exists());
        assert!(!temp.path.join(SOURCE_TEMP_FILE).exists());
    }

    #[test]
    fn clean_shutdown_removes_corrupt_snapshots_and_temps() {
        let temp = TempDir::new("clear-all");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        fs::write(temp.path.join(CORRUPT_FILE), b"corrupt").expect("write quarantined snapshot");
        fs::write(temp.path.join(SNAPSHOT_TEMP_FILE), b"partial").expect("write snapshot temp");
        fs::write(temp.path.join(SOURCE_TEMP_FILE), b"partial").expect("write source temp");
        let store = RecoveryStore::new(temp.path.clone());

        store.clear().expect("clear recovery state");
        assert!(!temp.path.join(CORRUPT_FILE).exists());
        assert!(!temp.path.join(SNAPSHOT_TEMP_FILE).exists());
        assert!(!temp.path.join(SOURCE_TEMP_FILE).exists());
    }
}
