//! Deterministic preflight checks for cutter geometry.

use crate::model::{CutJob, Point, Polyline};

use crate::geometry::{
    Bounds, BoundsGrid, EPSILON_MM, SegmentGrid, distance, paths_within, points_approx_eq,
    polyline_length, segment_bounds, segment_distance, segments_intersect,
};
use crate::units::CutUnits;

/// How serious a preflight finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// Informational, such as an open path that may be intentional.
    Info,
    /// The job can be sent, but the result may be poor.
    Warning,
    /// The job is likely to fail or produce unusable output.
    Error,
}

/// Stable category for a preflight finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueCode {
    /// The job has no paths.
    EmptyJob,
    /// A path has fewer than two points.
    DegeneratePath,
    /// A path is open rather than closed.
    OpenPath,
    /// A segment has zero length.
    ZeroLengthSegment,
    /// Consecutive points are duplicates.
    DuplicatePoints,
    /// Two paths describe the same geometry.
    DuplicatePath,
    /// A path crosses itself.
    SelfIntersection,
    /// A segment is shorter than the configured blade-width threshold.
    TinyFeature,
    /// Geometry falls outside the configured media.
    OutsideMedia,
}

/// One preflight finding.
#[derive(Clone, Debug, PartialEq)]
pub struct PreflightIssue {
    /// Stable category.
    pub code: IssueCode,
    /// Zero-based path index, when the finding belongs to one path.
    pub path: Option<usize>,
    /// How serious the finding is.
    pub severity: Severity,
    /// Operator-facing explanation.
    pub message: String,
}

/// Limits for preflight analysis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreflightOptions {
    /// Features shorter than this are reported, in millimetres.
    pub tiny_feature_mm: f32,
    /// Whether to run the self-intersection check. Segments are compared
    /// through a bucket index rather than every pair.
    pub check_self_intersections: bool,
    /// Paths whose geometry matches an earlier path within this distance are
    /// reported as duplicates, in millimetres.
    pub duplicate_tolerance_mm: f32,
    /// Sheet bounds in cutter millimetres, when media is known.
    pub media: Option<Bounds>,
    /// Units used in the finding messages.
    pub units: CutUnits,
}

impl Default for PreflightOptions {
    fn default() -> Self {
        Self {
            tiny_feature_mm: 0.25,
            check_self_intersections: true,
            duplicate_tolerance_mm: 0.05,
            media: None,
            units: CutUnits::Millimeters,
        }
    }
}

/// Summary and findings for one prepared job.
#[derive(Clone, Debug, PartialEq)]
pub struct PreflightReport {
    /// Number of paths in the job.
    pub path_count: usize,
    /// Number of points in the job.
    pub point_count: usize,
    /// Number of open paths.
    pub open_paths: usize,
    /// Number of closed paths.
    pub closed_paths: usize,
    /// Total drawn length, in millimetres.
    pub cut_length_mm: f32,
    /// Job speed in millimetres per second.
    pub speed_mm_s: u16,
    /// Number of passes the job will make.
    pub passes: u8,
    /// Artwork bounds, when the job has points.
    pub bounds: Option<Bounds>,
    /// Units quoted in the finding messages and the summary.
    pub units: CutUnits,
    /// Findings in discovery order.
    pub issues: Vec<PreflightIssue>,
}

impl PreflightReport {
    /// Whether any finding is an error or warning.
    pub fn needs_attention(&self) -> bool {
        self.issues
            .iter()
            .any(|issue| issue.severity != Severity::Info)
    }

    /// Whether any finding is severe enough to block a send.
    pub fn has_errors(&self) -> bool {
        self.issues
            .iter()
            .any(|issue| issue.severity == Severity::Error)
    }

    /// Estimated cutting time including all passes, at the job speed.
    pub fn estimated_seconds(&self) -> f32 {
        self.cut_length_mm * f32::from(self.passes.max(1)) / f32::from(self.speed_mm_s.max(1))
    }

    /// One-line operator summary.
    pub fn summary(&self) -> String {
        let problems = self
            .issues
            .iter()
            .filter(|issue| issue.severity != Severity::Info)
            .count();
        if problems == 0 {
            format!(
                "{} paths, {}, no blocking preflight findings",
                self.path_count,
                self.units.format_length(self.cut_length_mm)
            )
        } else {
            format!(
                "{} paths, {}, {} preflight finding(s)",
                self.path_count,
                self.units.format_length(self.cut_length_mm),
                problems
            )
        }
    }
}

/// Runs preflight checks against a prepared job.
pub fn inspect(job: &CutJob, options: PreflightOptions) -> PreflightReport {
    let mut report = PreflightReport {
        path_count: job.polylines.len(),
        point_count: job.polylines.iter().map(|path| path.points.len()).sum(),
        open_paths: 0,
        closed_paths: 0,
        cut_length_mm: job.polylines.iter().map(polyline_length).sum(),
        speed_mm_s: job.settings.speed_mm_s,
        passes: job.passes.max(1),
        bounds: Bounds::from_polylines(&job.polylines),
        units: options.units,
        issues: Vec::new(),
    };

    if job.polylines.is_empty() {
        report.issues.push(PreflightIssue {
            code: IssueCode::EmptyJob,
            path: None,
            severity: Severity::Error,
            message: "The cut job has no paths".to_string(),
        });
        return report;
    }

    for (index, path) in job.polylines.iter().enumerate() {
        if path.points.len() < 2 {
            report.issues.push(PreflightIssue {
                code: IssueCode::DegeneratePath,
                path: Some(index),
                severity: Severity::Error,
                message: format!("Path {} has fewer than two points", index + 1),
            });
            continue;
        }
        if path.closed {
            report.closed_paths += 1;
        } else {
            report.open_paths += 1;
            report.issues.push(PreflightIssue {
                code: IssueCode::OpenPath,
                path: Some(index),
                severity: Severity::Info,
                message: format!(
                    "Path {} is open; make sure a line is intentional",
                    index + 1
                ),
            });
        }

        let mut duplicates = 0usize;
        let mut shortest = f32::INFINITY;
        for pair in path.points.windows(2) {
            let length = distance(pair[0], pair[1]);
            shortest = shortest.min(length);
            if points_approx_eq(pair[0], pair[1]) {
                duplicates += 1;
            }
        }
        if path.closed
            && let (Some(first), Some(last)) = (path.points.first(), path.points.last())
        {
            shortest = shortest.min(distance(*last, *first));
            if points_approx_eq(*last, *first) {
                duplicates += 1;
            }
        }
        if duplicates > 0 {
            report.issues.push(PreflightIssue {
                code: IssueCode::DuplicatePoints,
                path: Some(index),
                severity: Severity::Warning,
                message: format!(
                    "Path {} has {duplicates} duplicate point pair(s)",
                    index + 1
                ),
            });
        }
        if shortest <= EPSILON_MM {
            report.issues.push(PreflightIssue {
                code: IssueCode::ZeroLengthSegment,
                path: Some(index),
                severity: Severity::Warning,
                message: format!("Path {} has a zero-length segment", index + 1),
            });
        } else if shortest < options.tiny_feature_mm {
            report.issues.push(PreflightIssue {
                code: IssueCode::TinyFeature,
                path: Some(index),
                severity: Severity::Warning,
                message: format!(
                    "Path {} has a {} feature, smaller than the {} preflight width",
                    index + 1,
                    options.units.format_length(shortest),
                    options.units.format_length(options.tiny_feature_mm)
                ),
            });
        }
        if options.tiny_feature_mm > EPSILON_MM
            && let Some(gap) = narrow_gap(path, options.tiny_feature_mm)
        {
            report.issues.push(PreflightIssue {
                code: IssueCode::TinyFeature,
                path: Some(index),
                severity: Severity::Warning,
                message: format!(
                    "Path {} has a {} gap between non-adjacent segments, narrower than the {} preflight width",
                    index + 1,
                    options.units.format_length(gap),
                    options.units.format_length(options.tiny_feature_mm)
                ),
            });
        }

        if options.check_self_intersections
            && path.points.len() >= 4
            && let Some((a, b)) = self_intersection(path)
        {
            report.issues.push(PreflightIssue {
                code: IssueCode::SelfIntersection,
                path: Some(index),
                severity: Severity::Warning,
                message: format!(
                    "Path {} crosses itself between segments {} and {}",
                    index + 1,
                    a + 1,
                    b + 1
                ),
            });
        }

        if let Some(media) = options.media
            && let Some(path_bounds) = Bounds::from_points(path.points.iter().copied())
            && (path_bounds.min_x < media.min_x - EPSILON_MM
                || path_bounds.min_y < media.min_y - EPSILON_MM
                || path_bounds.max_x > media.max_x + EPSILON_MM
                || path_bounds.max_y > media.max_y + EPSILON_MM)
        {
            report.issues.push(PreflightIssue {
                code: IssueCode::OutsideMedia,
                path: Some(index),
                severity: Severity::Error,
                message: format!(
                    "Path {} extends outside the {} media",
                    index + 1,
                    options.units.format_pair(media.width(), media.height())
                ),
            });
        }
    }

    let mut seen = BoundsGrid::new(1.0);
    let tolerance = options.duplicate_tolerance_mm.max(EPSILON_MM);
    for (index, path) in job.polylines.iter().enumerate() {
        let Some(bounds) = Bounds::from_points(path.points.iter().copied()) else {
            continue;
        };
        if seen
            .candidates(bounds)
            .iter()
            .any(|&previous| paths_within(&job.polylines[previous], path, tolerance))
        {
            report.issues.push(PreflightIssue {
                code: IssueCode::DuplicatePath,
                path: Some(index),
                severity: Severity::Warning,
                message: format!("Path {} duplicates an earlier path", index + 1),
            });
        }
        seen.insert(index, bounds);
    }

    report
}

fn self_intersection(path: &Polyline) -> Option<(usize, usize)> {
    let count = if path.closed {
        path.points.len()
    } else {
        path.points.len() - 1
    };
    if !(4..=1_500).contains(&count) {
        return None;
    }
    let bounds = Bounds::from_points(path.points.iter().copied())?;
    let segments: Vec<(Point, Point)> = (0..count)
        .map(|index| {
            (
                path.points[index],
                path.points[(index + 1) % path.points.len()],
            )
        })
        .collect();
    let mut grid = SegmentGrid::new(bounds.width(), bounds.height(), segments.len());
    for (index, (a, b)) in segments.iter().enumerate() {
        if distance(*a, *b) > EPSILON_MM {
            grid.insert(index, *a, *b);
        }
    }
    let mut best: Option<(usize, usize)> = None;
    for (first, (a, b)) in segments.iter().enumerate() {
        if distance(*a, *b) <= EPSILON_MM {
            continue;
        }
        let Some(segment) = segment_bounds(*a, *b) else {
            continue;
        };
        for second in grid.candidates(segment) {
            if second <= first + 1 || (first == 0 && second == count - 1 && path.closed) {
                continue;
            }
            let (c, d) = segments[second];
            if segments_intersect(*a, *b, c, d) && best.is_none_or(|pair| (first, second) < pair) {
                best = Some((first, second));
            }
        }
    }
    best
}

/// Smallest distance between non-adjacent segments of a path, when it is
/// below `threshold_mm`. Chord length alone does not catch a long, thin sliver
/// whose two long edges almost touch, and that is the shape that tears vinyl.
fn narrow_gap(path: &Polyline, threshold_mm: f32) -> Option<f32> {
    let count = if path.closed {
        path.points.len()
    } else {
        path.points.len().saturating_sub(1)
    };
    if count < 4 || threshold_mm <= EPSILON_MM {
        return None;
    }
    let bounds = Bounds::from_points(path.points.iter().copied())?;
    let segments: Vec<(Point, Point)> = (0..count)
        .map(|index| {
            (
                path.points[index],
                path.points[(index + 1) % path.points.len()],
            )
        })
        .collect();
    let mut grid = SegmentGrid::new(bounds.width(), bounds.height(), segments.len());
    for (index, (a, b)) in segments.iter().enumerate() {
        grid.insert(index, *a, *b);
    }
    let mut best = f32::INFINITY;
    for (first, (a, b)) in segments.iter().enumerate() {
        let Some(segment) = segment_bounds(*a, *b) else {
            continue;
        };
        let expanded = Bounds {
            min_x: segment.min_x - threshold_mm,
            min_y: segment.min_y - threshold_mm,
            max_x: segment.max_x + threshold_mm,
            max_y: segment.max_y + threshold_mm,
        };
        for second in grid.candidates(expanded) {
            if second <= first + 1 || (first == 0 && second == count - 1 && path.closed) {
                continue;
            }
            let (c, d) = segments[second];
            let gap = segment_distance(*a, *b, c, d);
            if gap > EPSILON_MM {
                best = best.min(gap);
            }
        }
    }
    (best < threshold_mm).then_some(best)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Point;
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
    fn a_clean_square_passes() {
        let report = inspect(&job(vec![square(10.0)]), PreflightOptions::default());
        assert!(!report.needs_attention());
        assert_eq!(report.closed_paths, 1);
        assert_eq!(report.path_count, 1);
    }

    #[test]
    fn duplicate_paths_and_tiny_features_are_reported() {
        let mut tiny = square(10.0);
        tiny.points.insert(1, Point::new(0.05, 0.0));
        let report = inspect(
            &job(vec![square(10.0), tiny, square(10.0)]),
            PreflightOptions::default(),
        );
        assert!(
            report
                .issues
                .iter()
                .any(|issue| issue.code == IssueCode::TinyFeature)
        );
        assert!(
            report
                .issues
                .iter()
                .any(|issue| issue.code == IssueCode::DuplicatePath)
        );
    }

    #[test]
    fn nearly_duplicate_paths_are_reported_within_the_tolerance() {
        let mut shifted = square(10.0);
        for point in &mut shifted.points {
            point.x += 0.02;
        }
        let report = inspect(
            &job(vec![square(10.0), shifted]),
            PreflightOptions::default(),
        );
        assert!(
            report
                .issues
                .iter()
                .any(|issue| issue.code == IssueCode::DuplicatePath),
            "a 0.02 mm shift should count as a duplicate: {:?}",
            report.issues
        );
    }

    #[test]
    fn a_narrow_gap_is_measured_between_non_adjacent_segments() {
        let slot = Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(100.0, 0.0),
                Point::new(100.0, 0.2),
                Point::new(0.0, 0.2),
            ],
            closed: true,
        };
        let gap = narrow_gap(&slot, 0.25).expect("the slot is narrower than 0.25 mm");
        assert!((gap - 0.2).abs() < 1.0e-3, "gap was {gap}");
        assert!(narrow_gap(&square(10.0), 0.25).is_none());
    }

    #[test]
    fn an_open_path_is_informational_not_blocking() {
        let path = Polyline {
            points: vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)],
            closed: false,
        };
        let report = inspect(&job(vec![path]), PreflightOptions::default());
        assert_eq!(report.open_paths, 1);
        assert!(!report.needs_attention());
    }

    #[test]
    fn geometry_outside_media_is_an_error() {
        let report = inspect(
            &job(vec![square(10.0)]),
            PreflightOptions {
                media: Some(Bounds {
                    min_x: 20.0,
                    min_y: 20.0,
                    max_x: 30.0,
                    max_y: 30.0,
                }),
                ..PreflightOptions::default()
            },
        );
        assert!(
            report
                .issues
                .iter()
                .any(|issue| issue.code == IssueCode::OutsideMedia)
        );
    }

    #[test]
    fn a_bow_tie_reports_a_self_intersection() {
        let path = Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(10.0, 10.0),
                Point::new(10.0, 0.0),
                Point::new(0.0, 10.0),
            ],
            closed: true,
        };
        let report = inspect(&job(vec![path]), PreflightOptions::default());
        assert!(
            report
                .issues
                .iter()
                .any(|issue| issue.code == IssueCode::SelfIntersection)
        );
    }
}
