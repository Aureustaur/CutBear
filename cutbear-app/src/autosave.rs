//! Crash-recovery autosaves for open projects.
//!
//! Snapshots use the same lossless `.rpsd` format as a normal project, so an
//! autosave keeps every layer and is read back by the existing importer. The
//! snapshot sits beside a small source-path file; after a clean shutdown both
//! are removed, while a crash leaves them for the next launch.
//!
//! Several CutBear instances can run at once on one machine, so each one claims
//! a numbered instance slot through an operating-system file lock and writes
//! `recovery-<slot>.rpsd`. The kernel releases the lock when the process exits,
//! is killed, or crashes, so a suspended, minimised, or unresponsive window
//! keeps its slot and a dead one frees it. Recovery restores the newest
//! snapshot that no live instance owns and leaves the snapshots of live
//! instances alone, so one window never overwrites another's recovery data.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use editor_core::{CanvasDoc, load_rpsd_file, save_rpsd_file};

/// How many CutBear instances may autosave at once.
pub(crate) const MAX_INSTANCES: usize = 4;
const LEGACY_SNAPSHOT_FILE: &str = "recovery.rpsd";
const LEGACY_SOURCE_FILE: &str = "source.path";
const LEGACY_CORRUPT_FILE: &str = "recovery.rpsd.corrupt";
/// Delay between edits and the next recovery write.
pub(crate) const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(2);

/// A recovered project and the file it was opened from, if any.
#[derive(Clone, Debug)]
pub(crate) struct RecoverySnapshot {
    pub doc: CanvasDoc,
    pub source_path: Option<PathBuf>,
}

fn snapshot_name(slot: usize) -> String {
    format!("recovery-{slot}.rpsd")
}

fn source_name(slot: usize) -> String {
    format!("source-{slot}.path")
}

fn corrupt_name(slot: usize) -> String {
    format!("recovery-{slot}.rpsd.corrupt")
}

fn lock_name(slot: usize) -> String {
    format!("instance-{slot}.lock")
}

/// The per-user state directory, honouring `XDG_STATE_HOME`.
pub(crate) fn state_root() -> PathBuf {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join(".local").join("state"))
        })
        .unwrap_or_else(std::env::temp_dir);
    state.join("cutbear").join("autosave")
}

/// An open handle that owns the operating system's exclusive lock on one slot.
///
/// Unix takes `flock(LOCK_EX)` on the open descriptor and Windows opens the
/// file with a zero share mode. Both are released by the kernel when the
/// process exits, is killed, or crashes, so a suspended, minimised, or briefly
/// unresponsive window keeps its slot and a dead one frees it immediately. The
/// file itself is never deleted: unlinking it would let two processes lock
/// different inodes at the same path and both believe they own the slot.
struct SlotHandle {
    file: fs::File,
}

impl SlotHandle {
    /// Opens `path` and takes its exclusive lock without blocking.
    ///
    /// `Ok(None)` means another live process holds the file.
    fn try_lock(path: &Path) -> Result<Option<Self>, String> {
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // A zero share mode is Windows' exclusive file lock: no other
            // handle can open the file until this one closes.
            options.share_mode(0);
        }
        let file = match options.open(path) {
            Ok(file) => file,
            #[cfg(windows)]
            Err(error) if sharing_violation(&error) => return Ok(None),
            Err(error) => {
                return Err(format!(
                    "failed to open the autosave lock {}: {error}",
                    path.display()
                ));
            }
        };
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            // SAFETY: `flock` only acts on the descriptor of `file`, which is
            // open and outlives the call, and touches no memory of ours.
            let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if locked != 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::WouldBlock {
                    return Ok(None);
                }
                return Err(format!(
                    "failed to lock the autosave file {}: {error}",
                    path.display()
                ));
            }
        }
        Ok(Some(Self { file }))
    }

    /// Records the owning process in the locked file, for diagnosis only.
    fn note_owner(&self) {
        use std::io::Seek;
        let mut file = &self.file;
        let _ = file
            .set_len(0)
            .and_then(|()| file.seek(std::io::SeekFrom::Start(0)))
            .and_then(|_| file.write_all(format!("{}\n", std::process::id()).as_bytes()))
            .and_then(|()| file.flush());
    }
}

/// How often a waiting writer retries the shared-state lock.
const LOCK_POLL: Duration = Duration::from_millis(5);
/// How long a writer waits before reporting that another window holds it.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// An exclusive lock on one shared-state file, held until dropped.
///
/// The send queue uses it to serialise its read-merge-write across windows, so
/// two windows saving at once cannot lose each other's batch, ledger entry, or
/// roll. It is the same operating-system lock the autosave slots use, so the
/// kernel releases it if the process dies in the middle of a save.
pub(crate) struct SharedLock {
    _handle: SlotHandle,
}

impl SharedLock {
    /// Takes the lock, waiting for another window that holds it.
    ///
    /// A save holds it for one short file write, so the wait is bounded well
    /// below anything an operator would notice; a stuck holder reports the
    /// timeout instead of hanging the window forever.
    pub(crate) fn acquire(path: &Path) -> Result<Self, String> {
        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            match SlotHandle::try_lock(path)? {
                Some(handle) => return Ok(Self { _handle: handle }),
                None if Instant::now() >= deadline => {
                    return Err(format!(
                        "timed out waiting for another CutBear window to finish writing {}",
                        path.display()
                    ));
                }
                None => std::thread::sleep(LOCK_POLL),
            }
        }
    }
}

#[cfg(windows)]
fn sharing_violation(error: &std::io::Error) -> bool {
    // ERROR_SHARING_VIOLATION and ERROR_ACCESS_DENIED are what Windows reports
    // when another handle owns the file under a zero share mode.
    matches!(error.raw_os_error(), Some(32) | Some(5))
}

/// Whether another live process still holds `slot`.
///
/// A free slot is locked for the length of the probe and released again, which
/// is safe because nothing can write that slot's snapshot until it is claimed.
/// An unreadable lock counts as held so recovery never touches live data.
fn slot_is_held(root: &Path, slot: usize) -> bool {
    match SlotHandle::try_lock(&root.join(lock_name(slot))) {
        Ok(Some(handle)) => {
            drop(handle);
            false
        }
        Ok(None) => true,
        Err(_) => true,
    }
}

/// An exclusive claim on one instance slot, held for the process lifetime.
pub(crate) struct InstanceLock {
    slot: usize,
    _handle: SlotHandle,
}

impl InstanceLock {
    /// Claims the first slot the operating system will lock.
    ///
    /// `Ok(None)` means every slot is held by a live instance.
    pub(crate) fn acquire(root: &Path) -> Result<Option<Self>, String> {
        fs::create_dir_all(root)
            .map_err(|error| format!("failed to create autosave directory: {error}"))?;
        for slot in 0..MAX_INSTANCES {
            if let Some(handle) = SlotHandle::try_lock(&root.join(lock_name(slot)))? {
                handle.note_owner();
                return Ok(Some(Self {
                    slot,
                    _handle: handle,
                }));
            }
        }
        Ok(None)
    }

    pub(crate) fn slot(&self) -> usize {
        self.slot
    }
}

/// The on-disk autosave location for one instance slot.
#[derive(Clone, Debug)]
pub(crate) struct RecoveryStore {
    root: PathBuf,
    slot: usize,
}

impl RecoveryStore {
    /// The first slot, used by tests that predate instance slots.
    #[cfg(test)]
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root, slot: 0 }
    }

    pub(crate) fn for_slot(root: PathBuf, slot: usize) -> Self {
        Self { root, slot }
    }

    #[cfg(test)]
    pub(crate) fn slot(&self) -> usize {
        self.slot
    }

    fn snapshot_path(&self) -> PathBuf {
        self.root.join(snapshot_name(self.slot))
    }

    fn source_path(&self) -> PathBuf {
        self.root.join(source_name(self.slot))
    }

    fn snapshot_temp_path(&self) -> PathBuf {
        self.root.join(format!("{}.tmp", snapshot_name(self.slot)))
    }

    fn source_temp_path(&self) -> PathBuf {
        self.root.join(format!("{}.tmp", source_name(self.slot)))
    }

    /// Writes a snapshot atomically enough that a crash never leaves a partial
    /// archive under the recovery name. The temporary file is synced before the
    /// rename, and the directory is synced after it where the platform supports
    /// opening a directory as a file.
    pub(crate) fn save(&self, doc: &CanvasDoc, source: Option<&Path>) -> Result<(), String> {
        fs::create_dir_all(&self.root)
            .map_err(|error| format!("failed to create autosave directory: {error}"))?;
        let snapshot = self.snapshot_path();
        let pending = self.snapshot_temp_path();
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

    /// Reads the newest snapshot that no live instance still owns. A corrupt
    /// snapshot is moved aside so it is kept for diagnosis but cannot block
    /// every launch, and a snapshot that was restored is consumed so the next
    /// launch does not restore it again.
    pub(crate) fn load(&self) -> Result<Option<RecoverySnapshot>, String> {
        self.cleanup_temps();
        let mut candidates = self.candidates();
        candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.modified));
        let mut restored = None;
        for candidate in &candidates {
            match load_rpsd_file(&candidate.snapshot) {
                Ok(doc) => {
                    let source_path = fs::read_to_string(&candidate.source)
                        .ok()
                        .map(|path| PathBuf::from(path.trim()))
                        .filter(|path| !path.as_os_str().is_empty());
                    restored = Some(RecoverySnapshot { doc, source_path });
                    break;
                }
                Err(_) => {
                    self.quarantine_corrupt(candidate);
                }
            }
        }
        // Every candidate belongs to this instance or to an instance that is
        // gone, so the leftovers are consumed whether or not one was valid.
        for candidate in &candidates {
            let _ = fs::remove_file(&candidate.snapshot);
            let _ = fs::remove_file(&candidate.source);
        }
        if !candidates.is_empty() {
            sync_parent(&self.snapshot_path())?;
        }
        Ok(restored)
    }

    /// A snapshot may be recovered when nothing can write it again: this
    /// instance's own slot (a crashed predecessor), a slot whose lock is gone or
    /// stale, or the single-instance files of an older release.
    fn candidates(&self) -> Vec<SnapshotCandidate> {
        let mut candidates = Vec::new();
        let mut push = |snapshot: PathBuf, source: PathBuf| {
            let Ok(metadata) = fs::metadata(&snapshot) else {
                return;
            };
            if !metadata.is_file() {
                return;
            }
            let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            candidates.push(SnapshotCandidate {
                snapshot,
                source,
                modified,
            });
        };
        push(
            self.root.join(LEGACY_SNAPSHOT_FILE),
            self.root.join(LEGACY_SOURCE_FILE),
        );
        push(self.snapshot_path(), self.source_path());
        for slot in 0..MAX_INSTANCES {
            if slot == self.slot {
                continue;
            }
            if slot_is_held(&self.root, slot) {
                continue;
            }
            push(
                self.root.join(snapshot_name(slot)),
                self.root.join(source_name(slot)),
            );
        }
        candidates
    }

    /// Removes recovery state after a clean shutdown.
    ///
    /// Only this instance's own files are removed, plus the single-instance
    /// files of an older release, which no live instance can own.
    pub(crate) fn clear(&self) -> Result<(), String> {
        for path in [
            self.snapshot_path(),
            self.source_path(),
            self.root.join(corrupt_name(self.slot)),
            self.snapshot_temp_path(),
            self.source_temp_path(),
            self.root.join(LEGACY_SNAPSHOT_FILE),
            self.root.join(LEGACY_SOURCE_FILE),
            self.root.join(LEGACY_CORRUPT_FILE),
        ] {
            remove_if_exists(&path)?;
        }
        sync_parent(&self.snapshot_path())?;
        Ok(())
    }

    fn cleanup_temps(&self) {
        let _ = remove_if_exists(&self.snapshot_temp_path());
        let _ = remove_if_exists(&self.source_temp_path());
        let _ = remove_if_exists(&self.root.join(format!("{LEGACY_SNAPSHOT_FILE}.tmp")));
        let _ = remove_if_exists(&self.root.join(format!("{LEGACY_SOURCE_FILE}.tmp")));
    }

    fn quarantine_corrupt(&self, candidate: &SnapshotCandidate) {
        let name = candidate
            .snapshot
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| snapshot_name(self.slot));
        let corrupt = self.root.join(format!("{name}.corrupt"));
        let _ = remove_if_exists(&corrupt);
        let _ = fs::rename(&candidate.snapshot, &corrupt);
        let _ = sync_parent(&corrupt);
    }
}

struct SnapshotCandidate {
    snapshot: PathBuf,
    source: PathBuf,
    modified: SystemTime,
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
    lock: Option<InstanceLock>,
    interval: Duration,
    last_attempt: Instant,
    /// Why autosave is off, when it could not claim a slot.
    disabled_reason: Option<String>,
}

impl AutosaveState {
    pub(crate) fn system() -> Self {
        Self::for_root(state_root(), AUTOSAVE_INTERVAL)
    }

    /// Claims an instance slot, or disables autosave when every slot is held by
    /// a live instance. The reason is kept so the window can say why.
    pub(crate) fn for_root(root: PathBuf, interval: Duration) -> Self {
        match InstanceLock::acquire(&root) {
            Ok(Some(lock)) => {
                Self::with_store(RecoveryStore::for_slot(root, lock.slot()), interval)
                    .with_lock(lock)
            }
            Ok(None) => Self::unavailable(format!(
                "Autosave is off: {MAX_INSTANCES} CutBear windows are already open and each keeps its own recovery snapshot."
            )),
            Err(error) => Self::unavailable(format!("Autosave is off: {error}")),
        }
    }

    fn with_lock(mut self, lock: InstanceLock) -> Self {
        self.lock = Some(lock);
        self
    }

    fn unavailable(reason: String) -> Self {
        Self {
            store: None,
            lock: None,
            interval: AUTOSAVE_INTERVAL,
            last_attempt: Instant::now(),
            disabled_reason: Some(reason),
        }
    }

    /// A state that never touches the filesystem, used by UI tests.
    #[cfg(test)]
    pub(crate) fn disabled() -> Self {
        Self {
            store: None,
            lock: None,
            interval: AUTOSAVE_INTERVAL,
            last_attempt: Instant::now(),
            disabled_reason: None,
        }
    }

    pub(crate) fn with_store(store: RecoveryStore, interval: Duration) -> Self {
        Self {
            store: Some(store),
            lock: None,
            interval,
            last_attempt: Instant::now()
                .checked_sub(interval)
                .unwrap_or_else(Instant::now),
            disabled_reason: None,
        }
    }

    /// Why autosave is off, when it could not claim an instance slot.
    pub(crate) fn disabled_reason(&self) -> Option<&str> {
        self.disabled_reason.as_deref()
    }

    /// The instance slot this window holds, when autosave claimed one.
    pub(crate) fn slot(&self) -> Option<usize> {
        self.store.as_ref().map(|store| store.slot)
    }

    /// Whether another window holds `slot` right now.
    ///
    /// Used by the shared send queue: a batch another live window confirmed is
    /// that window's to finish, so this one leaves it alone.
    pub(crate) fn foreign_slot_is_live(&self, slot: usize) -> bool {
        let Some(store) = &self.store else {
            return false;
        };
        if store.slot == slot {
            return false;
        }
        slot_is_held(&store.root, slot)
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

    /// Forgets this instance's snapshot from a different project.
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

    /// Drops recovery state and the instance slot when the application exits
    /// normally.
    pub(crate) fn shutdown(&mut self) {
        if let Some(store) = &self.store {
            let _ = store.clear();
        }
        self.lock = None;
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
            let path = std::env::temp_dir().join(format!(
                "cutbear-autosave-{label}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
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

    /// Backdates a file so two snapshots have a stable, ordered modification
    /// time; recovery picks the newest one.
    fn age(path: &Path, seconds: u64) {
        let file = fs::OpenOptions::new()
            .write(true)
            .open(path)
            .expect("open file to age it");
        file.set_modified(SystemTime::now() - Duration::from_secs(seconds))
            .expect("backdate file");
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
        age(&temp.path.join(snapshot_name(0)), 60);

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
    fn recovery_consumes_the_snapshot_it_restored() {
        let temp = TempDir::new("consume");
        let store = RecoveryStore::new(temp.path.clone());
        store
            .save(&document("Consumed"), None)
            .expect("save snapshot");
        assert!(temp.path.join(snapshot_name(0)).is_file());

        assert!(store.load().expect("first load").is_some());

        assert!(!temp.path.join(snapshot_name(0)).exists());
        assert!(store.load().expect("second load").is_none());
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
        assert!(!temp.path.join(snapshot_name(0)).exists());
        assert!(!temp.path.join(source_name(0)).exists());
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

        assert!(temp.path.join(snapshot_name(0)).is_file());
        assert!(temp.path.join(source_name(0)).is_file());
        assert!(!temp.path.join(format!("{}.tmp", snapshot_name(0))).exists());
        assert!(!temp.path.join(format!("{}.tmp", source_name(0))).exists());
    }

    #[test]
    fn corrupt_snapshot_is_quarantined_and_ignored() {
        let temp = TempDir::new("corrupt");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        fs::write(temp.path.join(snapshot_name(0)), b"not an rpsd archive")
            .expect("write corrupt snapshot");
        fs::write(temp.path.join(source_name(0)), b"/tmp/original.rpsd")
            .expect("write stale source path");
        let store = RecoveryStore::new(temp.path.clone());

        assert!(
            store
                .load()
                .expect("corrupt snapshot should not block startup")
                .is_none()
        );
        assert!(
            temp.path
                .join(format!("{}.corrupt", snapshot_name(0)))
                .is_file()
        );
        assert!(!temp.path.join(snapshot_name(0)).exists());
        assert!(!temp.path.join(source_name(0)).exists());
    }

    #[test]
    fn saving_without_a_source_removes_the_source_file() {
        let temp = TempDir::new("source-cleanup");
        let store = RecoveryStore::new(temp.path.clone());
        let doc = document("Source cleanup");

        store
            .save(&doc, Some(&temp.path.join("original.rpsd")))
            .expect("save with source");
        assert!(temp.path.join(source_name(0)).is_file());

        store.save(&doc, None).expect("save without source");
        assert!(!temp.path.join(source_name(0)).exists());
        assert!(!temp.path.join(format!("{}.tmp", source_name(0))).exists());
        assert!(temp.path.join(snapshot_name(0)).is_file());
    }

    #[test]
    fn load_cleans_stale_temp_files() {
        let temp = TempDir::new("stale-temps");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        fs::write(
            temp.path.join(format!("{}.tmp", snapshot_name(0))),
            b"partial",
        )
        .expect("write stale snapshot temp");
        fs::write(
            temp.path.join(format!("{}.tmp", source_name(0))),
            b"partial",
        )
        .expect("write stale source temp");
        let store = RecoveryStore::new(temp.path.clone());

        assert!(store.load().expect("load without snapshot").is_none());
        assert!(!temp.path.join(format!("{}.tmp", snapshot_name(0))).exists());
        assert!(!temp.path.join(format!("{}.tmp", source_name(0))).exists());
    }

    #[test]
    fn clean_shutdown_removes_corrupt_snapshots_and_temps() {
        let temp = TempDir::new("clear-all");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        fs::write(
            temp.path.join(format!("{}.corrupt", snapshot_name(0))),
            b"corrupt",
        )
        .expect("write quarantined snapshot");
        fs::write(
            temp.path.join(format!("{}.tmp", snapshot_name(0))),
            b"partial",
        )
        .expect("write snapshot temp");
        fs::write(
            temp.path.join(format!("{}.tmp", source_name(0))),
            b"partial",
        )
        .expect("write source temp");
        let store = RecoveryStore::new(temp.path.clone());

        store.clear().expect("clear recovery state");
        assert!(
            !temp
                .path
                .join(format!("{}.corrupt", snapshot_name(0)))
                .exists()
        );
        assert!(!temp.path.join(format!("{}.tmp", snapshot_name(0))).exists());
        assert!(!temp.path.join(format!("{}.tmp", source_name(0))).exists());
    }

    #[test]
    fn instance_slots_are_claimed_in_order_and_released_on_drop() {
        let temp = TempDir::new("slot-order");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        let first = InstanceLock::acquire(&temp.path)
            .expect("acquire first")
            .expect("slot 0 is free");
        let second = InstanceLock::acquire(&temp.path)
            .expect("acquire second")
            .expect("slot 1 is free");
        assert_eq!(first.slot(), 0);
        assert_eq!(second.slot(), 1);
        assert!(temp.path.join(lock_name(1)).is_file());

        drop(first);

        assert!(
            temp.path.join(lock_name(0)).is_file(),
            "the lock file stays; the kernel lock is what frees the slot"
        );
        let reused = InstanceLock::acquire(&temp.path)
            .expect("acquire reused")
            .expect("slot 0 is free again");
        assert_eq!(reused.slot(), 0);
    }

    #[test]
    fn every_slot_held_by_a_live_instance_disables_autosave() {
        let temp = TempDir::new("slots-full");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        let mut held = Vec::new();
        for _ in 0..MAX_INSTANCES {
            held.push(
                InstanceLock::acquire(&temp.path)
                    .expect("acquire slot")
                    .expect("a slot is free"),
            );
        }

        let autosave = AutosaveState::for_root(temp.path.clone(), Duration::ZERO);

        assert!(autosave.disabled_reason().is_some());
        assert!(autosave.load_recovery().expect("no snapshot").is_none());
        assert!(
            InstanceLock::acquire(&temp.path)
                .expect("acquire")
                .is_none()
        );
    }

    #[test]
    fn a_lock_file_left_by_a_dead_process_does_not_block_its_slot() {
        let temp = TempDir::new("abandoned-lock");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        // A process that died leaves the file behind with no kernel lock on it.
        fs::write(temp.path.join(lock_name(0)), b"999999\n").expect("write abandoned lock");
        assert!(!slot_is_held(&temp.path, 0));

        let lock = InstanceLock::acquire(&temp.path)
            .expect("acquire")
            .expect("the abandoned slot is reused");

        assert_eq!(lock.slot(), 0);
        let owner = fs::read_to_string(temp.path.join(lock_name(0))).expect("read lock");
        assert_eq!(owner.trim(), std::process::id().to_string());
    }

    #[test]
    fn a_slot_held_by_a_live_window_is_not_reused() {
        let temp = TempDir::new("live-lock");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        let live = InstanceLock::acquire(&temp.path)
            .expect("acquire")
            .expect("slot 0 is free");
        assert_eq!(live.slot(), 0);
        assert!(slot_is_held(&temp.path, 0));

        let lock = InstanceLock::acquire(&temp.path)
            .expect("acquire")
            .expect("a free slot exists");

        assert_eq!(lock.slot(), 1);
        let owner = fs::read_to_string(temp.path.join(lock_name(0))).expect("read live lock");
        assert_eq!(owner.trim(), std::process::id().to_string());
    }

    #[test]
    fn a_dropped_lock_frees_its_slot_immediately() {
        let temp = TempDir::new("drop-lock");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        let lock = InstanceLock::acquire(&temp.path)
            .expect("acquire")
            .expect("slot 0 is free");
        assert!(slot_is_held(&temp.path, lock.slot()));

        drop(lock);

        assert!(!slot_is_held(&temp.path, 0));
    }

    #[test]
    fn a_window_claims_the_first_free_slot() {
        let temp = TempDir::new("first-slot");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        let _first = InstanceLock::acquire(&temp.path)
            .expect("acquire")
            .expect("slot 0 is free");

        let autosave = AutosaveState::for_root(temp.path.clone(), Duration::ZERO);

        assert!(autosave.disabled_reason().is_none());
        assert_eq!(autosave.store.as_ref().map(RecoveryStore::slot), Some(1));
    }

    #[test]
    fn two_instances_keep_separate_snapshots() {
        let temp = TempDir::new("two-instances");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        let first_lock = InstanceLock::acquire(&temp.path)
            .expect("acquire first")
            .expect("slot 0");
        let second_lock = InstanceLock::acquire(&temp.path)
            .expect("acquire second")
            .expect("slot 1");
        let first = RecoveryStore::for_slot(temp.path.clone(), first_lock.slot());
        let second = RecoveryStore::for_slot(temp.path.clone(), second_lock.slot());

        first
            .save(&document("First window"), None)
            .expect("save first");
        second
            .save(&document("Second window"), None)
            .expect("save second");
        assert!(temp.path.join(snapshot_name(0)).is_file());
        assert!(temp.path.join(snapshot_name(1)).is_file());

        first.clear().expect("clear the first window");

        assert!(!temp.path.join(snapshot_name(0)).exists());
        assert!(
            temp.path.join(snapshot_name(1)).is_file(),
            "the other window's recovery data stays"
        );
    }

    #[test]
    fn recovery_picks_the_newest_abandoned_snapshot() {
        let temp = TempDir::new("newest-abandoned");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        RecoveryStore::for_slot(temp.path.clone(), 1)
            .save(&document("Older window"), None)
            .expect("save older");
        RecoveryStore::for_slot(temp.path.clone(), 2)
            .save(&document("Newer window"), None)
            .expect("save newer");
        age(&temp.path.join(snapshot_name(1)), 120);
        // Both locks are gone, so both snapshots were abandoned.

        let recovered = RecoveryStore::new(temp.path.clone())
            .load()
            .expect("load recovery")
            .expect("a snapshot is recovered");

        assert_eq!(recovered.doc.name, "Newer window");
        assert!(!temp.path.join(snapshot_name(1)).exists());
        assert!(!temp.path.join(snapshot_name(2)).exists());
    }

    #[test]
    fn recovery_leaves_a_live_instances_snapshot_alone() {
        let temp = TempDir::new("live-snapshot");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        let _live = InstanceLock::acquire(&temp.path)
            .expect("acquire")
            .expect("slot 0");
        RecoveryStore::for_slot(temp.path.clone(), 0)
            .save(&document("Live window"), None)
            .expect("save live snapshot");
        // This instance owns slot 1 and found an abandoned snapshot in slot 2.
        let _own = InstanceLock::acquire(&temp.path)
            .expect("acquire own")
            .expect("slot 1");
        RecoveryStore::for_slot(temp.path.clone(), 2)
            .save(&document("Crashed window"), None)
            .expect("save abandoned snapshot");

        let recovered = RecoveryStore::for_slot(temp.path.clone(), 1)
            .load()
            .expect("load recovery")
            .expect("the abandoned snapshot is recovered");

        assert_eq!(recovered.doc.name, "Crashed window");
        assert!(
            temp.path.join(snapshot_name(0)).is_file(),
            "the live window keeps its snapshot"
        );
    }

    #[test]
    fn a_corrupt_snapshot_does_not_hide_a_good_one() {
        let temp = TempDir::new("corrupt-then-good");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        fs::write(temp.path.join(snapshot_name(2)), b"not an rpsd archive")
            .expect("write corrupt snapshot");
        RecoveryStore::for_slot(temp.path.clone(), 1)
            .save(&document("Good window"), None)
            .expect("save good snapshot");
        age(&temp.path.join(snapshot_name(1)), 300);

        let recovered = RecoveryStore::new(temp.path.clone())
            .load()
            .expect("load recovery")
            .expect("the good snapshot is recovered");

        assert_eq!(recovered.doc.name, "Good window");
        assert!(
            temp.path
                .join(format!("{}.corrupt", snapshot_name(2)))
                .is_file()
        );
    }

    #[test]
    fn a_single_instance_snapshot_from_an_older_release_is_recovered() {
        let temp = TempDir::new("legacy-snapshot");
        fs::create_dir_all(&temp.path).expect("create autosave directory");
        let legacy = RecoveryStore::new(temp.path.join("legacy"));
        legacy
            .save(&document("Older release"), None)
            .expect("save legacy snapshot");
        fs::rename(
            temp.path.join("legacy").join(snapshot_name(0)),
            temp.path.join(LEGACY_SNAPSHOT_FILE),
        )
        .expect("move to the legacy name");
        fs::write(temp.path.join(LEGACY_SOURCE_FILE), b"/tmp/legacy.rpsd")
            .expect("write legacy source");

        let recovered = RecoveryStore::new(temp.path.clone())
            .load()
            .expect("load legacy recovery")
            .expect("the legacy snapshot is recovered");

        assert_eq!(recovered.doc.name, "Older release");
        assert_eq!(
            recovered.source_path.as_deref(),
            Some(Path::new("/tmp/legacy.rpsd"))
        );
        assert!(!temp.path.join(LEGACY_SNAPSHOT_FILE).exists());
    }
}
