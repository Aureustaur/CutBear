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

use crate::autosave::SharedLock;

const QUEUE_FILE: &str = "queue.json";
const QUEUE_TEMP_FILE: &str = "queue.json.tmp";
const QUEUE_CORRUPT_FILE: &str = "queue.json.corrupt";
/// Serialises the read-merge-write between windows sharing one queue file.
const QUEUE_LOCK_FILE: &str = "queue.lock";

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
    ///
    /// The read, merge, and write happen under the same operating-system file
    /// lock the autosave slots use, so two windows saving at the same moment
    /// cannot each read the queue before the other's write and then drop that
    /// batch, ledger entry, or roll.
    pub(crate) fn save(&self, saved: &SavedQueue, own_slot: Option<usize>) -> Result<(), String> {
        fs::create_dir_all(&self.root)
            .map_err(|error| format!("could not create the send queue directory: {error}"))?;
        let _lock = SharedLock::acquire(&self.root.join(QUEUE_LOCK_FILE))?;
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
    use cutbear_core::{CutJob, CutterSettings, Point, Polyline, RollStock};
    use cutbear_ui::{BatchSheetStatus, JobLedgerEntry, LedgerStatus, SavedBatch, SavedSheet};
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    use crate::autosave::SharedLock;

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

    fn ledger_entry(label: &str) -> JobLedgerEntry {
        JobLedgerEntry::new(
            label,
            "Roland CAMM-1 CM-24",
            LedgerStatus::Finished,
            2,
            2,
            None,
        )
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

    /// The lock is really taken: a save started while another window holds it
    /// must wait, not race past it and write a stale queue.
    #[test]
    fn a_save_waits_for_another_window_holding_the_queue_lock() {
        let root = temp_root("lock-wait");
        fs::create_dir_all(&root).expect("queue directory");
        let held = SharedLock::acquire(&root.join(QUEUE_LOCK_FILE)).expect("hold the queue lock");
        let store = QueueStore::new(root.clone());

        let handle = std::thread::spawn(move || store.save(&SavedQueue::default(), Some(0)));
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !root.join(QUEUE_FILE).exists(),
            "the save is waiting instead of writing"
        );

        drop(held);
        handle
            .join()
            .expect("the save thread finishes")
            .expect("the save lands once the lock is free");
        assert!(root.join(QUEUE_FILE).is_file());
        let _ = fs::remove_dir_all(root);
    }

    /// Two windows writing at once under heavy interleaving. Every batch,
    /// ledger entry, and roll one window saved must still be there afterwards.
    #[test]
    fn two_windows_saving_at_once_keep_every_batch_ledger_entry_and_roll() {
        let root = temp_root("hammer");
        let first = QueueStore::new(root.clone());
        let second = QueueStore::new(root.clone());
        let roll = RollStock::with_used(584.0, 750.0, 250.0).expect("a roll");
        let first_snapshot = SavedQueue {
            roll: Some(roll),
            ..saved_queue()
        };
        let batch = first_snapshot.batch.clone();
        let first_entries: Vec<_> = (0..10)
            .map(|index| ledger_entry(&format!("First {index}")))
            .collect();
        let second_entries: Vec<_> = (0..10)
            .map(|index| ledger_entry(&format!("Second {index}")))
            .collect();

        let barrier = Arc::new(Barrier::new(2));
        let first_handle = {
            let barrier = Arc::clone(&barrier);
            let entries = first_entries.clone();
            std::thread::spawn(move || {
                barrier.wait();
                for round in 0..100 {
                    let mut queue = first_snapshot.clone();
                    queue.ledger = entries[..=round % entries.len()].to_vec();
                    first.save(&queue, Some(0)).expect("the first window saves");
                }
            })
        };
        let second_handle = {
            let barrier = Arc::clone(&barrier);
            let entries = second_entries.clone();
            std::thread::spawn(move || {
                barrier.wait();
                for round in 0..100 {
                    let queue = SavedQueue {
                        ledger: entries[..=round % entries.len()].to_vec(),
                        ..SavedQueue::default()
                    };
                    second
                        .save(&queue, Some(1))
                        .expect("the second window saves");
                }
            })
        };
        first_handle.join().expect("the first window finishes");
        second_handle.join().expect("the second window finishes");

        let saved = QueueStore::new(root.clone())
            .load()
            .expect("the queue loads")
            .expect("a saved queue");
        assert_eq!(
            saved.batch, batch,
            "the parked batch survives every save from the other window"
        );
        assert_eq!(saved.roll, Some(roll), "the tracked roll survives");
        for entry in first_entries.iter().chain(second_entries.iter()) {
            assert!(
                saved.ledger.contains(entry),
                "the ledger lost {}",
                entry.label
            );
        }
        assert!(!root.join(QUEUE_TEMP_FILE).exists());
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
