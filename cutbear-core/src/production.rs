//! The production pipeline: cleanup, blade compensation, ordering, weeding,
//! and passes.

use crate::model::{CutJob, Point, Polyline};
use serde::{Deserialize, Serialize};

use crate::blade::{BladeSettings, compensate};
use crate::boolean::{BooleanOp, boolean};
use crate::geometry::{
    Bounds, BoundsGrid, EPSILON_MM, dedupe_points, distance, paths_within, simplify,
};
use crate::order::{CutOrder, OrderReport, optimize};
use crate::weeding::{WeedingReport, WeedingSettings, add_weeding};

/// Optional geometry cleanup before cutting.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CleanupOptions {
    /// Remove paths that cannot be cut.
    pub remove_degenerate: bool,
    /// Remove consecutive duplicate points.
    pub remove_duplicate_points: bool,
    /// Remove paths whose geometry duplicates an earlier path.
    pub remove_duplicate_paths: bool,
    /// Distance within which a path counts as a duplicate of an earlier path,
    /// in millimetres. Zero keeps only exactly equal paths.
    pub duplicate_tolerance_mm: f32,
    /// Ramer-Douglas-Peucker tolerance. Zero disables simplification.
    pub simplify_tolerance_mm: f32,
    /// Close an open path when its endpoints are within this distance. Zero
    /// disables automatic closing.
    pub close_gap_mm: f32,
}

impl Default for CleanupOptions {
    fn default() -> Self {
        Self {
            remove_degenerate: true,
            remove_duplicate_points: true,
            remove_duplicate_paths: true,
            duplicate_tolerance_mm: 0.05,
            simplify_tolerance_mm: 0.0,
            close_gap_mm: 0.0,
        }
    }
}

impl CleanupOptions {
    /// Clamps values to a safe range.
    pub fn sanitize(&mut self) {
        self.duplicate_tolerance_mm = if self.duplicate_tolerance_mm.is_finite() {
            self.duplicate_tolerance_mm.clamp(0.0, 0.5)
        } else {
            0.0
        };
        self.simplify_tolerance_mm = if self.simplify_tolerance_mm.is_finite() {
            self.simplify_tolerance_mm.clamp(0.0, 2.0)
        } else {
            0.0
        };
        self.close_gap_mm = if self.close_gap_mm.is_finite() {
            self.close_gap_mm.clamp(0.0, 2.0)
        } else {
            0.0
        };
    }
}

/// What cleanup changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CleanupReport {
    /// Paths removed as degenerate or duplicate.
    pub removed_paths: usize,
    /// Points removed as duplicates.
    pub removed_points: usize,
    /// Open paths that were closed.
    pub closed_paths: usize,
    /// Paths that were simplified.
    pub simplified_paths: usize,
}

/// Everything the production pipeline can change.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProductionSettings {
    /// Number of times each path is cut.
    pub passes: u8,
    /// Blade pivot offset in millimetres.
    pub blade_offset_mm: f32,
    /// Overcut past a closed path's start, in millimetres.
    pub overcut_mm: f32,
    /// Maximum miter extension as a multiple of the blade offset.
    pub miter_limit: f32,
    /// Geometry cleanup rules.
    pub cleanup: CleanupOptions,
    /// Whether to add an outer weeding box.
    pub weed_box: bool,
    /// Space between artwork and the weeding box, in millimetres.
    pub weed_margin_mm: f32,
    /// Add a horizontal split line through an empty band.
    pub weed_split_horizontal: bool,
    /// Add a vertical split line through an empty band.
    pub weed_split_vertical: bool,
    /// Split the waste into liftable sections wherever an empty band allows.
    pub weed_sections: bool,
    /// Reorder paths inside-out and reduce travel.
    pub optimize_order: bool,
    /// Weld overlapping closed paths into single contours after blade
    /// compensation. This is the setting that makes script and cursive
    /// lettering cut once instead of twice.
    pub weld_paths: bool,
}

impl Default for ProductionSettings {
    fn default() -> Self {
        Self {
            passes: 1,
            blade_offset_mm: 0.0,
            overcut_mm: 0.0,
            miter_limit: 4.0,
            cleanup: CleanupOptions::default(),
            weed_box: false,
            weed_margin_mm: 5.0,
            weed_split_horizontal: false,
            weed_split_vertical: false,
            weed_sections: false,
            optimize_order: true,
            weld_paths: false,
        }
    }
}

impl ProductionSettings {
    /// Clamps every field to a value the geometry engine can use.
    pub fn sanitize(&mut self) {
        self.passes = self.passes.clamp(1, 10);
        self.blade_offset_mm = finite_or(self.blade_offset_mm, 0.0).clamp(0.0, 2.0);
        self.overcut_mm = finite_or(self.overcut_mm, 0.0).clamp(0.0, 5.0);
        self.miter_limit = finite_or(self.miter_limit, 4.0).clamp(1.0, 20.0);
        self.weed_margin_mm = finite_or(self.weed_margin_mm, 5.0).clamp(0.0, 50.0);
        self.cleanup.sanitize();
    }
}

fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// What the production pipeline changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProductionReport {
    /// Cleanup counts.
    pub cleanup: CleanupReport,
    /// Ordering travel estimate.
    pub order: OrderReport,
    /// Weeding aids that were added.
    pub weeding: WeedingReport,
    /// Passes written into the job.
    pub passes: u8,
    /// Warnings from blade compensation and weeding.
    pub warnings: Vec<String>,
}

/// Applies cleanup, blade compensation, ordering, weeding, and passes to a job
/// in place. The returned report is suitable for the preflight panel.
///
/// A Weld is refused with a warning when the artwork is above the Boolean
/// segment limit or its boundary loops cannot be closed; the paths are then
/// cut unmerged rather than losing part of the job.
pub fn apply_production(job: &mut CutJob, settings: ProductionSettings) -> ProductionReport {
    let mut settings = settings;
    settings.sanitize();
    let (mut polylines, cleanup) = cleanup(&job.polylines, settings.cleanup);
    let (compensated, mut warnings) = compensate(
        &polylines,
        BladeSettings {
            offset_mm: settings.blade_offset_mm,
            overcut_mm: settings.overcut_mm,
            miter_limit: settings.miter_limit,
        },
    );
    polylines = compensated;
    if settings.weld_paths {
        let welded = boolean(BooleanOp::Weld, &polylines, &[]);
        for warning in &welded.warnings {
            warnings.push(format!("Weld: {warning}"));
        }
        if !welded.polylines.is_empty() {
            polylines = welded.polylines;
        }
    }
    let order = optimize(
        &mut polylines,
        if settings.optimize_order {
            CutOrder::InsideOut
        } else {
            CutOrder::AsIs
        },
        Point::new(0.0, 0.0),
    );
    let weeding = add_weeding(
        &mut polylines,
        WeedingSettings {
            box_enabled: settings.weed_box,
            margin_mm: settings.weed_margin_mm,
            horizontal_split: settings.weed_split_horizontal,
            vertical_split: settings.weed_split_vertical,
            section_splits: settings.weed_sections,
        },
    );
    warnings.extend(weeding.warnings.iter().cloned());
    job.polylines = polylines;
    job.passes = settings.passes;
    ProductionReport {
        cleanup,
        order,
        weeding,
        passes: settings.passes,
        warnings,
    }
}

fn cleanup(polylines: &[Polyline], options: CleanupOptions) -> (Vec<Polyline>, CleanupReport) {
    let mut options = options;
    options.sanitize();
    let mut report = CleanupReport::default();
    let mut out: Vec<Polyline> = Vec::with_capacity(polylines.len());
    let mut seen = BoundsGrid::new(1.0);
    let tolerance = options.duplicate_tolerance_mm.max(EPSILON_MM);
    for polyline in polylines {
        let original_count = polyline.points.len();
        let mut path = if options.remove_duplicate_points {
            dedupe_points(polyline)
        } else {
            polyline.clone()
        };
        if options.close_gap_mm > EPSILON_MM
            && !path.closed
            && path.points.len() >= 2
            && distance(path.points[0], *path.points.last().unwrap()) <= options.close_gap_mm
        {
            path.closed = true;
            if path.points.len() > 1
                && distance(path.points[0], *path.points.last().unwrap()) <= EPSILON_MM
            {
                path.points.pop();
            }
            report.closed_paths += 1;
        }
        if options.simplify_tolerance_mm > EPSILON_MM {
            let simplified = simplify(&path, options.simplify_tolerance_mm);
            if simplified.points.len() < path.points.len() {
                report.simplified_paths += 1;
            }
            path = simplified;
        }
        if options.remove_degenerate && path.points.len() < 2 {
            report.removed_paths += 1;
            continue;
        }
        if options.remove_duplicate_paths
            && let Some(bounds) = Bounds::from_points(path.points.iter().copied())
            && seen
                .candidates(bounds)
                .iter()
                .any(|&index| paths_within(&out[index], &path, tolerance))
        {
            report.removed_paths += 1;
            continue;
        }
        report.removed_points += original_count.saturating_sub(path.points.len());
        if let Some(bounds) = Bounds::from_points(path.points.iter().copied()) {
            seen.insert(out.len(), bounds);
        }
        out.push(path);
    }
    (out, report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::CutterSettings;

    fn square(size: f32) -> Polyline {
        Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(size, 0.0),
                Point::new(size, size),
                Point::new(0.0, size),
            ],
            closed: true,
        }
    }

    fn job(paths: Vec<Polyline>) -> CutJob {
        CutJob::new(paths, CutterSettings::new(80, 100))
    }

    #[test]
    fn cleanup_removes_duplicates_and_degenerate_paths() {
        let duplicate = square(10.0);
        let mut degenerate = square(5.0);
        degenerate.points.clear();
        let mut cut = job(vec![square(10.0), duplicate, degenerate]);
        let report = apply_production(
            &mut cut,
            ProductionSettings {
                optimize_order: false,
                ..ProductionSettings::default()
            },
        );
        assert_eq!(report.cleanup.removed_paths, 2);
        assert_eq!(cut.polylines.len(), 1);
    }

    #[test]
    fn nearly_duplicate_paths_are_removed_within_the_tolerance() {
        let mut shifted = square(10.0);
        for point in &mut shifted.points {
            point.x += 0.02;
        }
        let mut cut = job(vec![square(10.0), shifted]);
        let report = apply_production(
            &mut cut,
            ProductionSettings {
                optimize_order: false,
                ..ProductionSettings::default()
            },
        );
        assert_eq!(report.cleanup.removed_paths, 1);
        assert_eq!(cut.polylines.len(), 1);
    }

    #[test]
    fn blade_and_weeding_settings_reach_the_job() {
        let mut cut = job(vec![square(10.0)]);
        let report = apply_production(
            &mut cut,
            ProductionSettings {
                passes: 2,
                blade_offset_mm: 0.5,
                overcut_mm: 1.0,
                weed_box: true,
                optimize_order: false,
                ..ProductionSettings::default()
            },
        );
        assert_eq!(cut.passes, 2);
        assert!(report.weeding.added_box);
        assert_eq!(cut.polylines.len(), 2);
    }

    #[test]
    fn welding_merges_overlapping_squares_into_one_path() {
        let mut overlapping = square(10.0);
        for point in &mut overlapping.points {
            point.x += 5.0;
            point.y += 5.0;
        }
        let mut cut = job(vec![square(10.0), overlapping]);
        let report = apply_production(
            &mut cut,
            ProductionSettings {
                weld_paths: true,
                optimize_order: false,
                ..ProductionSettings::default()
            },
        );
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(cut.polylines.len(), 1);
        assert!(cut.polylines[0].closed);
    }

    #[test]
    fn a_weld_above_the_segment_limit_keeps_the_original_paths() {
        let zigzag = Polyline {
            points: (0..8_001)
                .map(|index| Point::new(index as f32 * 0.01, (index % 2) as f32))
                .collect(),
            closed: true,
        };
        let mut cut = job(vec![zigzag, square(10.0)]);
        let report = apply_production(
            &mut cut,
            ProductionSettings {
                weld_paths: true,
                optimize_order: false,
                ..ProductionSettings::default()
            },
        );
        assert_eq!(cut.polylines.len(), 2, "both paths are kept unmerged");
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("Weld:") && warning.contains("8000")),
            "{:?}",
            report.warnings
        );
    }

    #[test]
    fn passes_are_clamped_to_a_safe_range() {
        let mut cut = job(vec![square(10.0)]);
        apply_production(
            &mut cut,
            ProductionSettings {
                passes: 0,
                ..ProductionSettings::default()
            },
        );
        assert_eq!(cut.passes, 1);
    }
}
