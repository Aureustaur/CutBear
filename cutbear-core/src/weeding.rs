//! Weeding boxes and easy-weed split lines.

use crate::model::{Point, Polyline};
use serde::{Deserialize, Serialize};

use crate::geometry::{Bounds, EPSILON_MM};

/// Weeding aids added after the artwork has been prepared.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WeedingSettings {
    /// Draw a closed rectangle around the artwork.
    pub box_enabled: bool,
    /// Space between the artwork bounds and the box, in millimetres.
    pub margin_mm: f32,
    /// Add a horizontal split line through the largest empty horizontal band.
    pub horizontal_split: bool,
    /// Add a vertical split line through the largest empty vertical band.
    pub vertical_split: bool,
    /// Cut a split line through every empty band, so a large waste web comes up
    /// in liftable sections instead of one sheet-sized piece.
    pub section_splits: bool,
}

impl Default for WeedingSettings {
    fn default() -> Self {
        Self {
            box_enabled: false,
            margin_mm: 5.0,
            horizontal_split: false,
            vertical_split: false,
            section_splits: false,
        }
    }
}

impl WeedingSettings {
    /// Clamps the margin to a usable range.
    pub fn sanitize(&mut self) {
        self.margin_mm = if self.margin_mm.is_finite() {
            self.margin_mm.clamp(0.0, 50.0)
        } else {
            5.0
        };
    }
}

/// What the weeding pass added.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WeedingReport {
    /// Whether an outer box was added.
    pub added_box: bool,
    /// Whether a horizontal split line was added.
    pub added_horizontal_split: bool,
    /// Whether a vertical split line was added.
    pub added_vertical_split: bool,
    /// How many easy-weed section lines were added.
    pub added_section_splits: usize,
    /// Reasons a requested aid could not be placed.
    pub warnings: Vec<String>,
}

/// Adds a weeding box and safe split lines to the end of a prepared job.
///
/// Split lines are placed only in the largest empty band between path bounding
/// intervals, so a straight line cannot slice through a path. If the artwork
/// leaves no empty band, the line is skipped and a warning is returned rather
/// than cutting through the design.
pub fn add_weeding(polylines: &mut Vec<Polyline>, settings: WeedingSettings) -> WeedingReport {
    let mut settings = settings;
    settings.sanitize();
    let mut report = WeedingReport::default();
    let Some(content_bounds) = Bounds::from_polylines(polylines) else {
        return report;
    };
    if content_bounds.width() <= EPSILON_MM && content_bounds.height() <= EPSILON_MM {
        return report;
    }
    let extent = content_bounds.expand(settings.margin_mm);

    if settings.horizontal_split {
        match largest_gap(
            polylines
                .iter()
                .filter_map(|path| {
                    let bounds = Bounds::from_points(path.points.iter().copied())?;
                    Some((bounds.min_y, bounds.max_y))
                })
                .collect(),
            extent.min_y,
            extent.max_y,
        ) {
            Some(y) => {
                polylines.push(Polyline {
                    points: vec![Point::new(extent.min_x, y), Point::new(extent.max_x, y)],
                    closed: false,
                });
                report.added_horizontal_split = true;
            }
            None => report.warnings.push(
                "No empty horizontal band was found; the horizontal weed split was skipped"
                    .to_string(),
            ),
        }
    }

    if settings.vertical_split {
        match largest_gap(
            polylines
                .iter()
                .filter_map(|path| {
                    let bounds = Bounds::from_points(path.points.iter().copied())?;
                    Some((bounds.min_x, bounds.max_x))
                })
                .collect(),
            extent.min_x,
            extent.max_x,
        ) {
            Some(x) => {
                polylines.push(Polyline {
                    points: vec![Point::new(x, extent.min_y), Point::new(x, extent.max_y)],
                    closed: false,
                });
                report.added_vertical_split = true;
            }
            None => report.warnings.push(
                "No empty vertical band was found; the vertical weed split was skipped".to_string(),
            ),
        }
    }

    if settings.section_splits {
        for y in empty_bands(
            polylines.iter().filter_map(|path| {
                let bounds = Bounds::from_points(path.points.iter().copied())?;
                Some((bounds.min_y, bounds.max_y))
            }),
            content_bounds.min_y,
            content_bounds.max_y,
        ) {
            polylines.push(Polyline {
                points: vec![Point::new(extent.min_x, y), Point::new(extent.max_x, y)],
                closed: false,
            });
            report.added_section_splits += 1;
        }
        for x in empty_bands(
            polylines.iter().filter_map(|path| {
                let bounds = Bounds::from_points(path.points.iter().copied())?;
                Some((bounds.min_x, bounds.max_x))
            }),
            content_bounds.min_x,
            content_bounds.max_x,
        ) {
            polylines.push(Polyline {
                points: vec![Point::new(x, extent.min_y), Point::new(x, extent.max_y)],
                closed: false,
            });
            report.added_section_splits += 1;
        }
        if report.added_section_splits == 0 {
            report.warnings.push(
                "No empty band is wide enough for an easy-weed section line; nothing was added"
                    .to_string(),
            );
        }
    }

    if settings.box_enabled {
        polylines.push(Polyline {
            points: vec![
                Point::new(extent.min_x, extent.min_y),
                Point::new(extent.max_x, extent.min_y),
                Point::new(extent.max_x, extent.max_y),
                Point::new(extent.min_x, extent.max_y),
            ],
            closed: true,
        });
        report.added_box = true;
    }

    report
}

/// Every empty band between the path bounds along one axis, middle point of
/// each, so a split line can be placed without crossing a path. Narrower bands
/// than the easy-weed minimum are ignored: a cut there would not help.
fn empty_bands(intervals: impl Iterator<Item = (f32, f32)>, min: f32, max: f32) -> Vec<f32> {
    let mut intervals: Vec<(f32, f32)> = intervals
        .filter(|(start, end)| start.is_finite() && end.is_finite() && end >= start)
        .collect();
    if intervals.is_empty() || max - min <= MIN_SECTION_GAP_MM {
        return Vec::new();
    }
    intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut gaps = Vec::new();
    let mut covered_end = min;
    for (start, end) in intervals {
        let start = start.max(min);
        let end = end.min(max);
        if start - covered_end > MIN_SECTION_GAP_MM {
            gaps.push((covered_end + start) * 0.5);
        }
        covered_end = covered_end.max(end);
    }
    if max - covered_end > MIN_SECTION_GAP_MM {
        gaps.push((covered_end + max) * 0.5);
    }
    gaps
}

/// Narrowest empty band an easy-weed section line is placed in.
const MIN_SECTION_GAP_MM: f32 = 2.0;

fn largest_gap(mut intervals: Vec<(f32, f32)>, min: f32, max: f32) -> Option<f32> {
    if intervals.is_empty() || max - min <= EPSILON_MM {
        return None;
    }
    intervals.retain(|(start, end)| start.is_finite() && end.is_finite() && end >= start);
    if intervals.is_empty() {
        return None;
    }
    intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut covered_end = min;
    let mut best: Option<(f32, f32)> = None;
    for (start, end) in intervals {
        let start = start.max(min);
        let end = end.min(max);
        if start > covered_end + EPSILON_MM {
            let gap = start - covered_end;
            if best.is_none_or(|(best_gap, _)| gap > best_gap) {
                best = Some((gap, (covered_end + start) * 0.5));
            }
        }
        covered_end = covered_end.max(end);
    }
    if max > covered_end + EPSILON_MM {
        let gap = max - covered_end;
        if best.is_none_or(|(best_gap, _)| gap > best_gap) {
            best = Some((gap, (covered_end + max) * 0.5));
        }
    }
    best.map(|(_, position)| position)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(min_x: f32, min_y: f32, size: f32) -> Polyline {
        Polyline {
            points: vec![
                Point::new(min_x, min_y),
                Point::new(min_x + size, min_y),
                Point::new(min_x + size, min_y + size),
                Point::new(min_x, min_y + size),
            ],
            closed: true,
        }
    }

    #[test]
    fn a_box_wraps_the_artwork_with_the_requested_margin() {
        let mut paths = vec![square(0.0, 0.0, 10.0)];
        let report = add_weeding(
            &mut paths,
            WeedingSettings {
                box_enabled: true,
                margin_mm: 2.0,
                ..WeedingSettings::default()
            },
        );
        assert!(report.added_box);
        assert_eq!(paths.len(), 2);
        assert!(paths[1].closed);
        assert!(paths[1].points.contains(&Point::new(-2.0, -2.0)));
        assert!(paths[1].points.contains(&Point::new(12.0, 12.0)));
    }

    #[test]
    fn a_split_line_uses_the_empty_band_between_two_parts() {
        let mut paths = vec![square(0.0, 0.0, 10.0), square(0.0, 20.0, 10.0)];
        let report = add_weeding(
            &mut paths,
            WeedingSettings {
                horizontal_split: true,
                margin_mm: 1.0,
                ..WeedingSettings::default()
            },
        );
        assert!(report.added_horizontal_split);
        let split = paths.last().unwrap();
        assert!(!split.closed);
        assert!(split.points[0].y > 10.0 && split.points[0].y < 20.0);
    }

    #[test]
    fn easy_weed_sections_split_every_empty_band() {
        let mut paths = vec![
            square(0.0, 0.0, 10.0),
            square(20.0, 0.0, 10.0),
            square(40.0, 0.0, 10.0),
        ];
        let report = add_weeding(
            &mut paths,
            WeedingSettings {
                section_splits: true,
                margin_mm: 1.0,
                ..WeedingSettings::default()
            },
        );
        assert_eq!(report.added_section_splits, 2);
        let verticals: Vec<f32> = paths
            .iter()
            .filter(|path| !path.closed && path.points[0].x == path.points[1].x)
            .map(|path| path.points[0].x)
            .collect();
        assert!(verticals.iter().any(|x| *x > 10.0 && *x < 20.0));
        assert!(verticals.iter().any(|x| *x > 30.0 && *x < 40.0));
    }

    #[test]
    fn easy_weed_sections_skip_a_solid_weeding_area() {
        let mut paths = vec![square(0.0, 0.0, 20.0)];
        let report = add_weeding(
            &mut paths,
            WeedingSettings {
                section_splits: true,
                margin_mm: 1.0,
                ..WeedingSettings::default()
            },
        );
        assert_eq!(report.added_section_splits, 0);
        assert_eq!(paths.len(), 1);
        assert_eq!(report.warnings.len(), 1);
    }

    #[test]
    fn a_split_is_skipped_when_every_band_is_occupied() {
        let mut paths = vec![square(0.0, 0.0, 10.0)];
        let report = add_weeding(
            &mut paths,
            WeedingSettings {
                horizontal_split: true,
                margin_mm: 0.0,
                ..WeedingSettings::default()
            },
        );
        assert!(!report.added_horizontal_split);
        assert_eq!(report.warnings.len(), 1);
    }
}
