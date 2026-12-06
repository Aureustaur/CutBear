//! Vinyl roll accounting for repeated cut jobs.
//!
//! A roll is tracked by its width, the length left on it, and the length
//! already consumed. Placement still owns the cut layout; this module only
//! answers whether a job fits, what it will leave, and how much of the roll it
//! used. It does not track offcuts or a stock of separate rolls.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Largest roll length accepted by the media tracker, in millimetres.
pub const MAX_ROLL_LENGTH_MM: f32 = 200_000.0;

const EPSILON_MM: f32 = 1.0e-4;

/// Largest full vinyl width a stock accepts, in millimetres.
pub const MAX_VINYL_STOCK_WIDTH_MM: f32 = 2_000.0;

/// One vinyl stock: its full width, the edge margin reserved on each side, and
/// whether the edges carry a pin feed.
///
/// Pin-feed vinyl grips the tractor pins in strips along both edges, so only the
/// middle is cuttable: 15 in pin-feed paper with half an inch of pins on each
/// side leaves 14 in for artwork.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct VinylStock {
    /// Full width across the vinyl, pin strips included, in millimetres.
    pub full_width_mm: f32,
    /// Width reserved on each edge, in millimetres.
    pub edge_margin_mm: f32,
    /// Whether the edges are a pin feed.
    pub pin_feed: bool,
}

impl Default for VinylStock {
    fn default() -> Self {
        Self::plain(609.6)
    }
}

impl VinylStock {
    /// Plain vinyl or a sheet: the full width is usable.
    pub const fn plain(full_width_mm: f32) -> Self {
        Self {
            full_width_mm,
            edge_margin_mm: 0.0,
            pin_feed: false,
        }
    }

    /// Pin-feed vinyl with `edge_margin_mm` reserved on both edges.
    pub const fn pin_feed(full_width_mm: f32, edge_margin_mm: f32) -> Self {
        Self {
            full_width_mm,
            edge_margin_mm,
            pin_feed: true,
        }
    }

    /// Width the cutter may use between the edges, in millimetres.
    pub fn usable_width_mm(&self) -> f32 {
        (self.full_width_mm - 2.0 * self.edge_margin_mm).max(1.0)
    }

    /// The same stock with finite numbers, no margin on plain vinyl, and no more
    /// margin than leaves a millimetre between the pins.
    pub fn clamped(mut self) -> Self {
        if !self.full_width_mm.is_finite() {
            self.full_width_mm = 609.6;
        }
        self.full_width_mm = self.full_width_mm.clamp(1.0, MAX_VINYL_STOCK_WIDTH_MM);
        if !self.pin_feed || !self.edge_margin_mm.is_finite() {
            self.edge_margin_mm = 0.0;
        }
        self.edge_margin_mm = self
            .edge_margin_mm
            .clamp(0.0, (self.full_width_mm - 1.0).max(0.0) * 0.5);
        self
    }
}

/// A named vinyl stock offered by the cutter panel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VinylPreset {
    /// Stable key for settings and tests.
    pub id: &'static str,
    /// Label shown in the picker.
    pub label: &'static str,
    /// The stock it selects.
    pub stock: VinylStock,
}

/// Vinyl stocks offered by the cutter panel, widest first.
/// Longest name a saved vinyl size may carry.
pub const MAX_SAVED_VINYL_NAME: usize = 32;

/// The most saved vinyl sizes kept in the picker.
pub const MAX_SAVED_VINYL: usize = 12;

/// A vinyl size the user named and kept, shown beside the built-in presets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedVinyl {
    /// The name shown in the picker.
    pub name: String,
    /// The stock it selects.
    pub stock: VinylStock,
}

impl SavedVinyl {
    /// Trims the name to its limit and clamps the stock, rejecting an empty
    /// name so the picker never gets a blank row.
    pub fn sanitized(name: &str, stock: VinylStock) -> Option<Self> {
        let name: String = name.trim().chars().take(MAX_SAVED_VINYL_NAME).collect();
        if name.is_empty() {
            return None;
        }
        Some(Self {
            name,
            stock: stock.clamped(),
        })
    }
}

pub const VINYL_PRESETS: &[VinylPreset] = &[
    VinylPreset {
        id: "pin-15",
        label: "15 in pin feed · 14 in usable",
        stock: VinylStock::pin_feed(381.0, 12.7),
    },
    VinylPreset {
        id: "pin-12",
        label: "12 in pin feed · 11 in usable",
        stock: VinylStock::pin_feed(304.8, 12.7),
    },
    VinylPreset {
        id: "roll-24",
        label: "24 in roll",
        stock: VinylStock::plain(609.6),
    },
    VinylPreset {
        id: "roll-15",
        label: "15 in roll",
        stock: VinylStock::plain(381.0),
    },
    VinylPreset {
        id: "roll-12",
        label: "12 in roll",
        stock: VinylStock::plain(304.8),
    },
];

/// One loaded vinyl roll.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RollStock {
    /// Usable width across the roll, in millimetres.
    pub width_mm: f32,
    /// Vinyl left on the roll, in millimetres.
    pub remaining_mm: f32,
    /// Vinyl consumed by finished jobs, in millimetres.
    pub used_mm: f32,
}

/// What a planned job consumes from a roll.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RollUse {
    /// Job length along the roll, in millimetres.
    pub job_length_mm: f32,
    /// Vinyl left after the job, in millimetres.
    pub remaining_mm: f32,
    /// Vinyl consumed after the job, in millimetres.
    pub used_mm: f32,
    /// Share of the roll's original length consumed after the job, in percent.
    pub utilization_percent: f32,
}

/// Why a job cannot use a roll.
#[derive(Clone, Debug, PartialEq)]
pub enum RollError {
    /// The roll width or remaining length is not a positive finite number.
    InvalidRoll,
    /// The job width or length is not a positive finite number.
    InvalidJob,
    /// The job is wider than the roll.
    TooWide {
        /// Job width, in millimetres.
        job_width_mm: f32,
        /// Roll width, in millimetres.
        roll_width_mm: f32,
    },
    /// The roll does not have enough vinyl left.
    TooShort {
        /// Job length, in millimetres.
        job_length_mm: f32,
        /// Vinyl left on the roll, in millimetres.
        remaining_mm: f32,
    },
}

impl RollStock {
    /// A full roll with the given usable width and remaining length.
    pub fn new(width_mm: f32, remaining_mm: f32) -> Result<Self, RollError> {
        Self::with_used(width_mm, remaining_mm, 0.0)
    }

    /// A roll with its already consumed length, for restoring a saved counter.
    pub fn with_used(width_mm: f32, remaining_mm: f32, used_mm: f32) -> Result<Self, RollError> {
        if !width_mm.is_finite()
            || width_mm <= 0.0
            || !remaining_mm.is_finite()
            || remaining_mm < 0.0
            || !used_mm.is_finite()
            || used_mm < 0.0
        {
            return Err(RollError::InvalidRoll);
        }
        Ok(Self {
            width_mm,
            remaining_mm,
            used_mm,
        })
    }

    /// Loaded length of the roll: consumed plus remaining, in millimetres.
    pub fn total_mm(&self) -> f32 {
        self.used_mm + self.remaining_mm
    }

    /// Changes the loaded length while keeping the consumed length.
    ///
    /// A length shorter than what was already consumed leaves no remaining
    /// vinyl and does not reduce the consumed counter.
    pub fn set_length_mm(&mut self, length_mm: f32) -> Result<(), RollError> {
        if !length_mm.is_finite() || length_mm <= 0.0 {
            return Err(RollError::InvalidRoll);
        }
        self.remaining_mm = (length_mm - self.used_mm).max(0.0);
        Ok(())
    }

    /// Plans a job without changing the roll.
    pub fn plan(&self, job_width_mm: f32, job_length_mm: f32) -> Result<RollUse, RollError> {
        if !job_width_mm.is_finite()
            || job_width_mm <= 0.0
            || !job_length_mm.is_finite()
            || job_length_mm <= 0.0
        {
            return Err(RollError::InvalidJob);
        }
        if job_width_mm > self.width_mm + EPSILON_MM {
            return Err(RollError::TooWide {
                job_width_mm,
                roll_width_mm: self.width_mm,
            });
        }
        if job_length_mm > self.remaining_mm + EPSILON_MM {
            return Err(RollError::TooShort {
                job_length_mm,
                remaining_mm: self.remaining_mm,
            });
        }
        let remaining_mm = (self.remaining_mm - job_length_mm).max(0.0);
        let used_mm = self.used_mm + job_length_mm;
        let total_mm = used_mm + remaining_mm;
        let utilization_percent = if total_mm > EPSILON_MM {
            used_mm / total_mm * 100.0
        } else {
            0.0
        };
        Ok(RollUse {
            job_length_mm,
            remaining_mm,
            used_mm,
            utilization_percent,
        })
    }

    /// Plans a job and subtracts its length from the roll.
    pub fn consume(&mut self, job_width_mm: f32, job_length_mm: f32) -> Result<RollUse, RollError> {
        let plan = self.plan(job_width_mm, job_length_mm)?;
        self.remaining_mm = plan.remaining_mm;
        self.used_mm = plan.used_mm;
        Ok(plan)
    }

    /// Share of the roll's original length already consumed, in percent.
    pub fn utilization_percent(&self) -> f32 {
        let total_mm = self.total_mm();
        if total_mm > EPSILON_MM {
            self.used_mm / total_mm * 100.0
        } else {
            0.0
        }
    }
}

impl fmt::Display for RollError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRoll => {
                write!(f, "roll width and remaining length must be positive")
            }
            Self::InvalidJob => write!(f, "job width and length must be positive"),
            Self::TooWide {
                job_width_mm,
                roll_width_mm,
            } => write!(
                f,
                "the job is {job_width_mm:.1} mm wide but the roll is {roll_width_mm:.1} mm"
            ),
            Self::TooShort {
                job_length_mm,
                remaining_mm,
            } => write!(
                f,
                "the job needs {job_length_mm:.1} mm but only {remaining_mm:.1} mm is left"
            ),
        }
    }
}

impl std::error::Error for RollError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fifteen_inch_pin_feed_leaves_fourteen_inches_usable() {
        let stock = VinylStock::pin_feed(381.0, 12.7);

        assert!((stock.usable_width_mm() - 355.6).abs() < 0.01);
    }

    #[test]
    fn plain_vinyl_keeps_its_full_width_and_drops_any_margin() {
        let stock = VinylStock::pin_feed(600.0, 12.7);

        assert!((stock.usable_width_mm() - 574.6).abs() < 0.01);
        assert!(VinylStock::plain(600.0).usable_width_mm() - 600.0 < 0.01);
        assert!(VinylStock::plain(600.0).clamped().edge_margin_mm.abs() < 0.01);
    }

    #[test]
    fn a_pin_margin_larger_than_the_sheet_is_clamped() {
        let stock = VinylStock::pin_feed(100.0, 80.0).clamped();

        assert!(stock.edge_margin_mm <= 49.5);
        assert!(stock.usable_width_mm() >= 1.0);
    }

    #[test]
    fn the_picker_offers_the_fifteen_inch_pin_feed() {
        let preset = VINYL_PRESETS
            .iter()
            .find(|preset| preset.id == "pin-15")
            .expect("the pin-feed preset");
        assert!(preset.stock.pin_feed);
        assert!((preset.stock.usable_width_mm() - 355.6).abs() < 0.01);
    }

    #[test]
    fn a_saved_size_trims_its_name_and_clamps_its_stock() {
        let saved = SavedVinyl::sanitized("  Shop pin  ", VinylStock::pin_feed(100.0, 80.0))
            .expect("a named stock");

        assert_eq!(saved.name, "Shop pin");
        assert!(saved.stock.edge_margin_mm <= 49.5);
        assert!(SavedVinyl::sanitized("   ", VinylStock::plain(300.0)).is_none());
        let long = SavedVinyl::sanitized(&"x".repeat(80), VinylStock::plain(300.0))
            .expect("a long name is cut to its limit");
        assert_eq!(long.name.chars().count(), MAX_SAVED_VINYL_NAME);
    }

    #[test]
    fn a_job_deducts_its_length_and_reports_use() {
        let mut roll = RollStock::new(600.0, 1_000.0).expect("roll");
        let used = roll.consume(500.0, 250.0).expect("job fits");

        assert!((used.remaining_mm - 750.0).abs() < 1e-4);
        assert!((roll.remaining_mm - 750.0).abs() < 1e-4);
        assert!((roll.used_mm - 250.0).abs() < 1e-4);
        assert!((roll.utilization_percent() - 25.0).abs() < 1e-4);
    }

    #[test]
    fn changing_the_loaded_length_keeps_the_consumed_length() {
        let mut roll = RollStock::with_used(600.0, 750.0, 250.0).expect("roll");

        roll.set_length_mm(2_000.0).expect("longer roll");

        assert!((roll.used_mm - 250.0).abs() < 1e-4);
        assert!((roll.remaining_mm - 1_750.0).abs() < 1e-4);
        assert!((roll.total_mm() - 2_000.0).abs() < 1e-4);
    }

    #[test]
    fn a_job_narrower_than_the_roll_still_fits() {
        let roll = RollStock::new(600.0, 500.0).expect("roll");

        assert!(roll.plan(300.0, 500.0).is_ok());
    }

    #[test]
    fn a_wide_job_is_rejected() {
        let roll = RollStock::new(600.0, 500.0).expect("roll");

        assert!(matches!(
            roll.plan(601.0, 100.0),
            Err(RollError::TooWide { .. })
        ));
    }

    #[test]
    fn a_short_roll_is_rejected_without_changing_it() {
        let mut roll = RollStock::new(600.0, 100.0).expect("roll");

        assert!(matches!(
            roll.consume(300.0, 101.0),
            Err(RollError::TooShort { .. })
        ));
        assert!((roll.remaining_mm - 100.0).abs() < 1e-4);
        assert!(roll.used_mm.abs() < 1e-4);
    }

    #[test]
    fn an_empty_roll_cannot_take_another_job() {
        let mut roll = RollStock::new(600.0, 10.0).expect("roll");
        roll.consume(300.0, 10.0).expect("last job");

        assert!(matches!(
            roll.plan(300.0, 1.0),
            Err(RollError::TooShort { .. })
        ));
        assert!((roll.utilization_percent() - 100.0).abs() < 1e-4);
    }
}
