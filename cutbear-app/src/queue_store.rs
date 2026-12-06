//! Persistent send queue and job ledger.
//!
//! The queue lives in the per-user state directory next to the autosaves. A
//! write goes to a temporary file, is synced, then renamed, so an interrupted
//! save leaves the previous queue readable. A corrupt file is quarantined
//! instead of blocking every launch.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use cutbear_ui::{SEND_QUEUE_VERSION, SavedQueue};

const QUEUE_FILE: &str = "queue.json";
const QUEUE_TEMP_FILE: &str = "queue.json.tmp";
const QUEUE_CORRUPT_FILE: &str = "queue.json.corrupt";

/// On-disk location for the send queue.
#[derive(Clone, Debug)]
pub(crate) struct QueueStore {
    root: PathBuf,
}

impl QueueStore {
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
        Self::new(state.join("cutbear").join("send"))
    }

    fn queue_path(&self) -> PathBuf {
        self.root.join(QUEUE_FILE)
    }

    /// Reads the last queue and ledger. A corrupt file is moved aside.
    pub(crate) fn load(&self) -> Result<Option<SavedQueue>, String> {
        let path = self.queue_path();
        if !path.is_file() {
            return Ok(None);
        }
        let source = match fs::read_to_string(&path) {
            Ok(source) => source,
            Err(error) => return Err(format!("could not read saved send queue: {error}")),
        };
        let saved: SavedQueue = match serde_json::from_str(&source) {
            Ok(saved) => saved,
            Err(_) => {
                let _ = fs::rename(&path, self.root.join(QUEUE_CORRUPT_FILE));
                return Ok(None);
            }
        };
        if saved.version > SEND_QUEUE_VERSION {
            return Err(format!(
                "saved send queue version {} is newer than this build supports",
                saved.version
            ));
        }
        Ok(Some(saved))
    }

    /// Replaces the queue atomically enough that a crash keeps the previous
    /// readable file, merging with whatever another window left there so a
    /// shared machine never loses a batch, ledger entry, or roll.
    ///
    /// `own_slot` is this window's autosave slot, so a batch it finished leaves
    /// the file while another window's unfinished batch stays.
    pub(crate) fn save(&self, saved: &SavedQueue, own_slot: Option<usize>) -> Result<(), String> {
        let merged = match self.load()? {
            Some(disk) => saved.clone().merged_with(disk, own_slot),
            None => saved.clone(),
        };
        self.write(&merged)
    }

    fn write(&self, saved: &SavedQueue) -> Result<(), String> {
        fs::create_dir_all(&self.root)
            .map_err(|error| format!("could not create the send queue directory: {error}"))?;
        let path = self.queue_path();
        let pending = self.root.join(QUEUE_TEMP_FILE);
        let source = serde_json::to_vec(saved)
            .map_err(|error| format!("could not encode the send queue: {error}"))?;
        let result = (|| -> Result<(), String> {
            write_synced(&pending, &source)?;
            fs::rename(&pending, &path)
                .map_err(|error| format!("could not finish the send queue save: {error}"))?;
            sync_parent(&path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&pending);
        }
        result
    }

    /// Writes a snapshot during shutdown, ignoring a missing queue directory.
    pub(crate) fn save_quietly(&self, saved: &SavedQueue, own_slot: Option<usize>) {
        let _ = self.save(saved, own_slot);
    }
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = File::create(path)
        .map_err(|error| format!("could not create {}: {error}", path.display()))?;
    file.write_all(bytes)
        .map_err(|error| format!("could not write {}: {error}", path.display()))?;
    file.sync_all()
        .map_err(|error| format!("could not sync {}: {error}", path.display()))
}

fn sync_parent(path: &Path) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    match File::open(parent).and_then(|file| file.sync_all()) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Ok(()),
        Err(error) => Err(format!("could not sync {}: {error}", parent.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cutbear_core::{CutJob, CutterSettings, Point, Polyline};
    use cutbear_ui::{BatchSheetStatus, JobLedgerEntry, LedgerStatus, SavedBatch, SavedSheet};

    fn saved_queue() -> SavedQueue {
        let job = CutJob::new(
            vec![Polyline {
                points: vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)],
                closed: false,
            }],
            CutterSettings::new(80, 100),
        );
        SavedQueue {
            version: SEND_QUEUE_VERSION,
            batch: Some(SavedBatch {
                sheets: vec![SavedSheet {
                    index: 1,
                    column: 1,
                    row: 1,
                    label: String::new(),
                    job,
                    height_mm: 10.0,
                    status: BatchSheetStatus::Sending,
                    completed_paths: 3,
                }],
                current: Some(0),
                cancelled: false,
                profile: cutbear_core::CAMM1_CM24.into(),
                port: Some(PathBuf::from("/dev/ttyUSB0")),
                owner: Some(0),
            }),
            ledger: vec![JobLedgerEntry::new(
                "Sheet 1 of 2",
                "Roland CAMM-1 CM-24",
                LedgerStatus::Finished,
                4,
                4,
                None,
            )],
            roll: None,
        }
    }

    fn temp_root(label: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("cutbear-queue-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        root
    }

    #[test]
    fn a_queue_round_trips_with_its_checkpoint_and_ledger() {
        let root = temp_root("round-trip");
        let store = QueueStore::new(root.clone());
        let expected = saved_queue();

        store.save(&expected, Some(0)).expect("queue should save");
        let loaded = store.load().expect("queue should load");

        assert_eq!(loaded, Some(expected));
        assert!(!root.join(QUEUE_TEMP_FILE).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn colour_and_tool_change_labels_round_trip_exactly() {
        let root = temp_root("labels");
        let store = QueueStore::new(root.clone());
        let colour_label = "Colour #112233 · 2 copies · 2 layer(s)";
        let tool_label = "Change tool · cut 1 path(s)";
        let mut expected = saved_queue();
        let batch = expected.batch.as_mut().expect("a saved batch");
        batch.sheets[0].label = colour_label.to_string();
        let mut tool = batch.sheets[0].clone();
        tool.index = 2;
        tool.row = 2;
        tool.status = BatchSheetStatus::Pending;
        tool.label = tool_label.to_string();
        batch.sheets.push(tool);

        store.save(&expected, Some(0)).expect("queue should save");
        let loaded = store
            .load()
            .expect("queue should load")
            .expect("a saved queue");

        assert_eq!(loaded, expected);
        let batch = loaded.batch.expect("a restored batch").into_batch();
        assert_eq!(batch.sheets[0].display_label(), colour_label);
        assert_eq!(batch.sheets[1].display_label(), tool_label);
        assert_ne!(batch.sheets[0].display_label(), "Sheet 1");
        assert_ne!(batch.sheets[1].display_label(), "Sheet 2");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_second_window_does_not_erase_the_unfinished_batch() {
        let root = temp_root("shared-batch");
        let first = QueueStore::new(root.clone());
        let second = QueueStore::new(root.clone());

        first
            .save(&saved_queue(), Some(0))
            .expect("first window saves its batch");
        // A window that never restored the batch writes its empty queue and
        // exits; the parked batch must still be there for the window that owns
        // it and for the next launch after a crash.
        second
            .save(&SavedQueue::default(), Some(1))
            .expect("second window saves");

        let loaded = second.load().expect("queue should load");
        assert_eq!(loaded.and_then(|queue| queue.batch), saved_queue().batch);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn the_window_that_finished_the_batch_clears_it() {
        let root = temp_root("shared-clear");
        let store = QueueStore::new(root.clone());

        store
            .save(&saved_queue(), Some(0))
            .expect("the owning window saves its batch");
        store
            .save(&SavedQueue::default(), Some(0))
            .expect("a finished batch leaves");

        let loaded = store.load().expect("queue should load");
        assert!(loaded.is_some_and(|queue| queue.batch.is_none()));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_corrupt_queue_is_quarantined_instead_of_blocking_launch() {
        let root = temp_root("corrupt");
        fs::create_dir_all(&root).expect("queue directory");
        fs::write(root.join(QUEUE_FILE), b"not a queue").expect("corrupt queue");
        let store = QueueStore::new(root.clone());

        assert_eq!(store.load().expect("corrupt queue is ignored"), None);
        assert!(root.join(QUEUE_CORRUPT_FILE).is_file());
        let _ = fs::remove_dir_all(root);
    }
}
