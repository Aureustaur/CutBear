//! Artwork offset and inset for growing or shrinking finished cut paths.
//!
//! Distances use the same units as the polylines, so the editor passes
//! document pixels and the cutter passes millimetres. A positive distance
//! grows every closed contour outward and a negative distance shrinks it
//! inward. Open paths have no unambiguous side, so they are reported back
//! unchanged instead of producing two unrelated edges.

use crate::blade::offset_closed;
use crate::geometry::{EPSILON_MM, dedupe_points, signed_area};
use crate::model::Polyline;

/// Largest offset distance accepted, in path units.
pub const MAX_OFFSET_DISTANCE: f32 = 10_000.0;

/// Offset paths and the paths that were left as they were.
#[derive(Clone, Debug, PartialEq)]
pub struct OffsetResult {
    /// Offset closed contours, plus every path that could not be offset.
    pub polylines: Vec<Polyline>,
    /// Why a path was left unchanged, in path order.
    pub warnings: Vec<String>,
}

/// Why an offset pass produced no geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OffsetError {
    /// The distance was zero, negative zero, or not a number.
    InvalidDistance,
    /// The distance was larger than any document could need.
    TooFar {
        /// The rejected distance, in path units.
        distance: f32,
    },
    /// No path could be offset and nothing was left.
    NothingLeft,
}

impl std::fmt::Display for OffsetError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidDistance => write!(out, "Use an offset distance greater than zero"),
            Self::TooFar { distance } => {
                write!(out, "{distance} is too large to offset artwork")
            }
            Self::NothingLeft => write!(
                out,
                "No closed path could be offset; trace the artwork or draw closed paths first"
            ),
        }
    }
}

impl std::error::Error for OffsetError {}

/// Offsets every closed contour by `distance`.
///
/// Positive distances grow a contour outward and negative distances shrink it
/// inward. Open paths are kept unchanged with a warning, because offsetting
/// one would produce two unrelated edges. A contour that collapses or turns
/// inside out during an inset is left out with a warning instead of
/// producing a self-intersecting path. `miter_limit` caps a sharp corner at
/// that multiple of the distance, exactly as blade compensation does.
pub fn offset_polylines(
    polylines: &[Polyline],
    distance: f32,
    miter_limit: f32,
) -> Result<OffsetResult, OffsetError> {
    if !distance.is_finite() || distance.abs() <= EPSILON_MM {
        return Err(OffsetError::InvalidDistance);
    }
    if distance.abs() > MAX_OFFSET_DISTANCE {
        return Err(OffsetError::TooFar { distance });
    }

    let mut out = Vec::with_capacity(polylines.len());
    let mut warnings = Vec::new();
    for (index, polyline) in polylines.iter().enumerate() {
        let path = dedupe_points(polyline);
        if !path.closed || path.points.len() < 3 {
            out.push(path);
            warnings.push(format!(
                "Path {} is open, so it was not offset",
                index + 1
            ));
            continue;
        }
        let Some(offset) = offset_closed(&path, distance, miter_limit) else {
            out.push(path);
            warnings.push(format!("Path {} could not be offset", index + 1));
            continue;
        };
        let before = signed_area(&path);
        let after = signed_area(&offset);
        let winding_flipped = match (before, after) {
            (Some(before), Some(after)) => before * after <= 0.0,
            _ => true,
        };
        // An inset that overshoots the contour keeps its winding but turns
        // every edge around, so the edge directions are the last check.
        let collapsed = winding_flipped || edges_reversed(&path, &offset);
        if collapsed {
            warnings.push(format!(
                "Path {} shrank past itself at {distance:.3} and was left out",
                index + 1
            ));
            continue;
        }
        out.push(offset);
    }

    if out.is_empty() {
        return Err(OffsetError::NothingLeft);
    }
    Ok(OffsetResult { polylines: out, warnings })
}

/// Whether any edge of `offset` runs against the matching edge of `path`,
/// which happens when an inset passes itself.
fn edges_reversed(path: &Polyline, offset: &Polyline) -> bool {
    if path.points.len() != offset.points.len() || path.points.len() < 3 {
        return false;
    }
    let count = path.points.len();
    for index in 0..count {
        let next = (index + 1) % count;
        let before = path.points[next].x - path.points[index].x;
        let before_y = path.points[next].y - path.points[index].y;
        let after = offset.points[next].x - offset.points[index].x;
        let after_y = offset.points[next].y - offset.points[index].y;
        let dot = before * after + before_y * after_y;
        if dot < 0.0 {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Point;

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

    #[test]
    fn a_positive_distance_grows_the_contour() {
        let result = offset_polylines(&[square(10.0)], 1.0, 4.0).expect("the square offsets");

        assert!(result.warnings.is_empty());
        assert_eq!(result.polylines.len(), 1);
        let points = &result.polylines[0].points;
        assert!(points[0].approx_eq(Point::new(-1.0, -1.0)));
        assert!(points[2].approx_eq(Point::new(11.0, 11.0)));
        assert!(result.polylines[0].closed);
    }

    #[test]
    fn a_negative_distance_shrinks_the_contour() {
        let result = offset_polylines(&[square(10.0)], -1.0, 4.0).expect("the square insets");

        assert!(result.warnings.is_empty());
        let points = &result.polylines[0].points;
        assert!(points[0].approx_eq(Point::new(1.0, 1.0)));
        assert!(points[2].approx_eq(Point::new(9.0, 9.0)));
    }

    #[test]
    fn an_inset_past_the_contour_drops_it() {
        let result = offset_polylines(&[square(10.0)], -6.0, 4.0);

        assert_eq!(result, Err(OffsetError::NothingLeft));
    }

    #[test]
    fn open_paths_are_kept_with_a_warning() {
        let line = Polyline {
            points: vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)],
            closed: false,
        };

        let result = offset_polylines(&[line.clone(), square(10.0)], 0.5, 4.0).expect("offset");

        assert_eq!(result.polylines[0], line);
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].contains("open"));
        assert_eq!(result.polylines.len(), 2);
    }

    #[test]
    fn an_unusable_distance_is_refused() {
        assert_eq!(
            offset_polylines(&[square(10.0)], 0.0, 4.0),
            Err(OffsetError::InvalidDistance)
        );
        assert_eq!(
            offset_polylines(&[square(10.0)], f32::NAN, 4.0),
            Err(OffsetError::InvalidDistance)
        );
        assert!(matches!(
            offset_polylines(&[square(10.0)], MAX_OFFSET_DISTANCE * 2.0, 4.0),
            Err(OffsetError::TooFar { .. })
        ));
    }
}
