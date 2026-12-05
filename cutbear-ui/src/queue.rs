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
    SerialConfig,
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
    pub roll: Option<SavedRoll>,
}

/// A loaded roll copied into the queue file.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedRoll {
    pub width_mm: f32,
    pub remaining_mm: f32,
    pub used_mm: f32,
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
            setup_note: Box::leak(self.setup_note.into_boxed_str()),
        }
    }
}

/// One saved batch sheet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedSheet {
    pub index: u32,
    pub column: u32,
    pub row: u32,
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
        }
    }
}

impl SavedBatch {
    /// Restores every still-unfinished sheet as waiting, never as sending.
    pub fn into_batch(self) -> CutBatch {
        CutBatch {
            sheets: self
                .sheets
                .into_iter()
                .map(|sheet| BatchSheet {
                    index: sheet.index,
                    column: sheet.column,
                    row: sheet.row,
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
