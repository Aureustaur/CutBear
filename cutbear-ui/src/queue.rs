//! Persisted send queue and recent-job ledger.
//!
//! The queue stores captured sheet geometry, the machine profile that was
//! selected, the port, and how many paths the worker already flushed. A
//! `Sending` sheet is restored as `Pending`, so a restart can continue from
//! the saved checkpoint instead of re-cutting the whole sheet.
//!
//! The ledger is a bounded recent-job list. It is not used to resume; it
//! records what finished, failed, or was cancelled.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use cutbear_core::{
    CUSTOM_CUTTER_ID, CUTTER_PROFILES, CustomCutter, CutterLimits, CutterProfile, Protocol,
    RollStock, SerialConfig,
};
use serde::{Deserialize, Serialize};

use crate::{BatchSheet, BatchSheetStatus, CutBatch};

/// Version written by this build.
pub const SEND_QUEUE_VERSION: u32 = 1;
/// Most recent jobs kept in the ledger.
pub const MAX_LEDGER_ENTRIES: usize = 50;

const fn queue_version() -> u32 {
    SEND_QUEUE_VERSION
}

/// The persistent part of the send state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedQueue {
    /// Format version.
    #[serde(default = "queue_version")]
    pub version: u32,
    /// Unfinished batch, if one was saved.
    #[serde(default)]
    pub batch: Option<SavedBatch>,
    /// Most recent terminal jobs, newest first.
    #[serde(default)]
    pub ledger: Vec<JobLedgerEntry>,
    /// The loaded roll, when one was tracked.
    #[serde(default)]
    pub roll: Option<RollStock>,
}

impl Default for SavedQueue {
    fn default() -> Self {
        Self {
            version: SEND_QUEUE_VERSION,
            batch: None,
            ledger: Vec::new(),
            roll: None,
        }
    }
}

/// A machine profile copied into the queue file.
///
/// `CutterProfile` itself borrows its names for the process lifetime, so the
/// queue stores owned strings and resolves a built-in or installed machine
/// first. An unknown profile keeps its saved limits and dialect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedProfile {
    pub id: String,
    pub name: String,
    pub limits: CutterLimits,
    pub serial: SerialConfig,
    pub protocol: Protocol,
    #[serde(default)]
    pub tool_commands: cutbear_core::profile::ToolCommands,
    #[serde(default)]
    pub motor_hold: bool,
    #[serde(default)]
    pub blade_offset: cutbear_core::profile::BladeOffset,
    pub setup_note: String,
}

impl From<CutterProfile> for SavedProfile {
    fn from(profile: CutterProfile) -> Self {
        Self {
            id: profile.id.to_string(),
            name: profile.display_name.to_string(),
            limits: profile.limits,
            serial: profile.serial,
            protocol: profile.protocol,
            tool_commands: profile.tool_commands,
            motor_hold: profile.motor_hold,
            blade_offset: profile.blade_offset,
            setup_note: profile.setup_note.to_string(),
        }
    }
}

impl SavedProfile {
    /// Resolves a saved profile back to a usable one.
    pub fn into_profile(self) -> CutterProfile {
        if let Some(profile) = CUTTER_PROFILES.iter().find(|profile| profile.id == self.id) {
            return *profile;
        }
        if self.id == CUSTOM_CUTTER_ID {
            return CustomCutter {
                limits: self.limits,
                serial: self.serial,
                protocol: self.protocol,
                tool_commands: self.tool_commands,
                motor_hold: self.motor_hold,
                blade_offset: self.blade_offset,
            }
            .profile();
        }
        // An installed machine can be removed while a queue is parked. The
        // saved limits still replay the stream, and leaking the owned names
        // keeps `CutterProfile`'s static labels without discarding settings.
        CutterProfile {
            id: Box::leak(self.id.into_boxed_str()),
            display_name: Box::leak(self.name.into_boxed_str()),
            limits: self.limits,
            serial: self.serial,
            protocol: self.protocol,
            tool_commands: self.tool_commands,
            motor_hold: self.motor_hold,
            blade_offset: self.blade_offset,
            setup_note: Box::leak(self.setup_note.into_boxed_str()),
            status_query: None,
        }
    }
}

/// One saved batch sheet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedSheet {
    pub index: u32,
    pub column: u32,
    pub row: u32,
    #[serde(default)]
    pub label: String,
    pub job: cutbear_core::CutJob,
    #[serde(default)]
    pub height_mm: f32,
    pub status: BatchSheetStatus,
    #[serde(default)]
    pub completed_paths: usize,
}

/// A saved operator-confirmed batch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedBatch {
    pub sheets: Vec<SavedSheet>,
    pub current: Option<usize>,
    pub cancelled: bool,
    pub profile: SavedProfile,
    pub port: Option<PathBuf>,
    /// The instance slot that confirmed this batch, when a window claimed it.
    /// A queue written before instance slots existed has no owner.
    #[serde(default)]
    pub owner: Option<usize>,
}

impl CutBatch {
    /// Copies the unchanged geometry and progress into a queue record.
    pub fn saved(&self) -> SavedBatch {
        SavedBatch {
            sheets: self
                .sheets
                .iter()
                .map(|sheet| SavedSheet {
                    index: sheet.index,
                    column: sheet.column,
                    row: sheet.row,
                    label: sheet.display_label(),
                    job: sheet.job.clone(),
                    height_mm: sheet.height_mm,
                    status: sheet.status,
                    completed_paths: sheet.completed_paths,
                })
                .collect(),
            current: self.current,
            cancelled: self.cancelled,
            profile: self.profile.into(),
            port: self.port.clone(),
            owner: None,
        }
    }
}

impl SavedBatch {
    /// Restores every still-unfinished sheet as waiting, never as sending.
    pub fn into_batch(self) -> CutBatch {
        CutBatch {
            kind: crate::BatchKind::Sheets,
            sheets: self
                .sheets
                .into_iter()
                .map(|sheet| BatchSheet {
                    index: sheet.index,
                    column: sheet.column,
                    row: sheet.row,
                    label: sheet.label,
                    job: sheet.job,
                    height_mm: sheet.height_mm,
                    status: match sheet.status {
                        BatchSheetStatus::Sending => BatchSheetStatus::Pending,
                        other => other,
                    },
                    completed_paths: sheet.completed_paths,
                })
                .collect(),
            current: None,
            cancelled: self.cancelled,
            profile: self.profile.into_profile(),
            port: self.port,
        }
    }
}

impl SavedQueue {
    /// Merges this window's snapshot into the queue another window left on
    /// disk, so neither window erases the other's work on a shared machine.
    ///
    /// A batch belongs to the window that confirmed it. This window writes its
    /// own batch whenever it has one; otherwise a batch owned by another slot
    /// stays where it is, because only that window can finish or cancel it, and
    /// a batch with no live owner stays too so a crash checkpoint survives. A
    /// batch this window owns and has finished is dropped, which is how a
    /// cleared batch leaves the file. The ledger is the union of both windows,
    /// newest first, and a tracked roll wins over an untracked one.
    pub fn merged_with(self, disk: SavedQueue, own_slot: Option<usize>) -> SavedQueue {
        let disk_batch = match disk.batch {
            Some(batch) if batch.owner.is_none() || batch.owner != own_slot => Some(batch),
            _ => None,
        };
        let batch = self.batch.or(disk_batch);
        let mut ledger = self.ledger;
        for entry in disk.ledger {
            if !ledger.contains(&entry) {
                ledger.push(entry);
            }
        }
        ledger.truncate(MAX_LEDGER_ENTRIES);
        SavedQueue {
            version: SEND_QUEUE_VERSION,
            batch,
            ledger,
            roll: self.roll.or(disk.roll),
        }
    }
}

/// How a ledger entry ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LedgerStatus {
    /// Every path was flushed.
    Finished,
    /// The worker or transport failed.
    Failed,
    /// The operator cancelled the job.
    Cancelled,
}

impl LedgerStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Finished => "Finished",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }
}

/// One recent terminal job.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobLedgerEntry {
    /// Operator-facing job or sheet label.
    pub label: String,
    /// Machine name at the time of the job.
    pub profile: String,
    /// Terminal status.
    pub status: LedgerStatus,
    /// Paths reported flushed.
    pub completed_paths: usize,
    /// Paths the job requested, including passes.
    pub total_paths: usize,
    /// Completion time in seconds since the Unix epoch.
    pub finished_unix_s: u64,
    /// Failure or cancellation message, when there was one.
    pub message: Option<String>,
}

impl JobLedgerEntry {
    pub fn new(
        label: impl Into<String>,
        profile: impl Into<String>,
        status: LedgerStatus,
        completed_paths: usize,
        total_paths: usize,
        message: Option<String>,
    ) -> Self {
        Self {
            label: label.into(),
            profile: profile.into(),
            status,
            completed_paths,
            total_paths,
            finished_unix_s: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_secs()),
            message,
        }
    }
}

#[cfg(test)]
mod merge_tests {
    use super::*;
    use cutbear_core::{CAMM1_CM24, CutJob, CutterSettings, Point, Polyline};

    fn queue_with_batch(owner: Option<usize>) -> SavedQueue {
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
                    status: BatchSheetStatus::Pending,
                    completed_paths: 0,
                }],
                current: None,
                cancelled: false,
                profile: CAMM1_CM24.into(),
                port: None,
                owner,
            }),
            ledger: Vec::new(),
            roll: None,
        }
    }

    fn entry(label: &str) -> JobLedgerEntry {
        JobLedgerEntry::new(
            label,
            "Roland CAMM-1 CM-24",
            LedgerStatus::Finished,
            2,
            2,
            None,
        )
    }

    #[test]
    fn another_windows_batch_survives_this_window_saving_without_one() {
        let disk = queue_with_batch(Some(1));

        let merged = SavedQueue::default().merged_with(disk, Some(0));

        assert_eq!(merged.batch.and_then(|batch| batch.owner), Some(1));
    }

    #[test]
    fn a_batch_with_no_owner_stays_until_a_window_resumes_it() {
        let disk = queue_with_batch(None);

        let merged = SavedQueue::default().merged_with(disk.clone(), Some(2));

        assert_eq!(merged.batch, disk.batch);
    }

    #[test]
    fn a_window_that_finishes_its_batch_clears_it() {
        let disk = queue_with_batch(Some(3));

        let merged = SavedQueue::default().merged_with(disk, Some(3));

        assert!(merged.batch.is_none(), "our own finished batch leaves");
    }

    #[test]
    fn this_windows_batch_wins_and_the_ledger_is_a_union() {
        let sheet_two = entry("Sheet 2");
        let mut ours = queue_with_batch(Some(0));
        ours.ledger = vec![sheet_two.clone()];
        let mut disk = queue_with_batch(Some(1));
        disk.ledger = vec![entry("Sheet 1"), sheet_two];

        let merged = ours.merged_with(disk, Some(0));

        assert_eq!(merged.batch.and_then(|batch| batch.owner), Some(0));
        let labels: Vec<&str> = merged
            .ledger
            .iter()
            .map(|entry| entry.label.as_str())
            .collect();
        assert_eq!(labels, ["Sheet 2", "Sheet 1"]);
    }

    #[test]
    fn the_ledger_stays_bounded_and_a_tracked_roll_wins() {
        let ours = SavedQueue::default();
        let disk = SavedQueue {
            ledger: (0..MAX_LEDGER_ENTRIES + 5)
                .map(|index| entry(&format!("Job {index}")))
                .collect(),
            roll: Some(RollStock::with_used(600.0, 500.0, 100.0).expect("a valid roll")),
            ..SavedQueue::default()
        };

        let merged = ours.merged_with(disk.clone(), Some(0));

        assert_eq!(merged.ledger.len(), MAX_LEDGER_ENTRIES);
        assert_eq!(merged.roll, disk.roll);
    }
}
