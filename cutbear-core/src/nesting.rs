//! Deterministic true-shape nesting for cutter artwork.
//!
//! A bounding-box grid wastes vinyl around an irregular outline. This
//! placer compares the actual cut segments and closed contours, so two parts
//! may share an interlocking region as long as their edges stay `gap_mm`
//! apart. It places parts in input order with a bottom-left heuristic and
//! tries 0/90/180/270 degree rotations. A closed hole is filled with an
//! even-odd rule, so a part may sit inside it, but shared cut lines are not
//! merged yet.

use std::fmt;

use crate::geometry::{
    Bounds, EPSILON_MM, SegmentGrid, point_in_polygon, segment_bounds, segment_distance,
};
use crate::model::{Point, Polyline};

/// Largest number of parts accepted in one nesting pass.
pub const MAX_NEST_PARTS: usize = 100;

/// Largest total point count accepted in one nesting pass.
pub const MAX_NEST_POINTS: usize = 20_000;

/// Candidate positions kept per placement step.
const MAX_NEST_CANDIDATES: usize = 256;

/// Placement constraints for one nesting pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NestOptions {
    /// Usable media width in millimetres.
    pub media_width_mm: f32,
    /// Usable media length in millimetres.
    pub media_length_mm: f32,
    /// Minimum clearance between two cut edges in millimetres.
    pub gap_mm: f32,
    /// Try quarter-turn rotations for each part.
    pub rotate: bool,
}

/// One part placed on the media.
#[derive(Clone, Debug, PartialEq)]
pub struct NestedPart {
    /// Index of the input part.
    pub input_index: usize,
    /// Rotation applied before placement: 0, 90, 180, or 270.
    pub rotation_degrees: u16,
    /// Translation applied after rotation, in millimetres.
    pub offset: Point,
    /// Part geometry already rotated and translated.
    pub polylines: Vec<Polyline>,
}

/// A completed nesting pass.
#[derive(Clone, Debug, PartialEq)]
pub struct NestResult {
    /// Placed parts in input order.
    pub parts: Vec<NestedPart>,
    /// Used media width in millimetres.
    pub width_mm: f32,
    /// Used media length in millimetres.
    pub length_mm: f32,
}

/// Why a nesting pass could not complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NestError {
    /// Media width or length is not positive and finite.
    InvalidMedia,
    /// The gap is negative or not finite.
    InvalidGap,
    /// There were no parts to place.
    NoParts,
    /// More parts than [`MAX_NEST_PARTS`].
    TooManyParts {
        /// Requested part count.
        count: usize,
        /// Maximum accepted part count.
        max: usize,
    },
    /// More points than [`MAX_NEST_POINTS`].
    TooManyPoints {
        /// Total requested point count.
        count: usize,
        /// Maximum accepted point count.
        max: usize,
    },
    /// One part did not fit in the remaining media.
    DoesNotFit {
        /// Index of the part that did not fit.
        part: usize,
    },
}

impl fmt::Display for NestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMedia => write!(f, "nesting media must be greater than zero"),
            Self::InvalidGap => write!(f, "the nesting gap must be zero or greater"),
            Self::NoParts => write!(f, "nesting needs at least one part"),
            Self::TooManyParts { count, max } => write!(
                f,
                "the nesting pass has {count} parts; the limit is {max}. Cut fewer copies"
            ),
            Self::TooManyPoints { count, max } => write!(
                f,
                "the nesting pass has {count} points; the limit is {max}. Simplify or cut fewer copies"
            ),
            Self::DoesNotFit { part } => write!(
                f,
                "nested part {} does not fit the remaining media",
                part + 1
            ),
        }
    }
}

/// Places copies of one part with true-shape nesting.
pub fn nest_copies(
    part: &[Polyline],
    copies: usize,
    options: NestOptions,
) -> Result<NestResult, NestError> {
    let parts = (0..copies).map(|_| part.to_vec()).collect::<Vec<_>>();
    nest_parts(&parts, options)
}

/// Places each input part in order with a bottom-left true-shape search.
pub fn nest_parts(parts: &[Vec<Polyline>], options: NestOptions) -> Result<NestResult, NestError> {
    if !options.media_width_mm.is_finite()
        || !options.media_length_mm.is_finite()
        || options.media_width_mm <= 0.0
        || options.media_length_mm <= 0.0
    {
        return Err(NestError::InvalidMedia);
    }
    if !options.gap_mm.is_finite() || options.gap_mm < 0.0 {
        return Err(NestError::InvalidGap);
    }
    if parts.is_empty() {
        return Err(NestError::NoParts);
    }
    if parts.len() > MAX_NEST_PARTS {
        return Err(NestError::TooManyParts {
            count: parts.len(),
            max: MAX_NEST_PARTS,
        });
    }
    let points: usize = parts
        .iter()
        .flat_map(|part| part.iter())
        .map(|polyline| polyline.points.len())
        .sum();
    if points > MAX_NEST_POINTS {
        return Err(NestError::TooManyPoints {
            count: points,
            max: MAX_NEST_POINTS,
        });
    }

    let rotations: &[u16] = if options.rotate {
        &[0, 90, 180, 270]
    } else {
        &[0]
    };
    let mut placed: Vec<NestedPart> = Vec::with_capacity(parts.len());
    for (index, part) in parts.iter().enumerate() {
        let candidates = if placed.is_empty() {
            vec![Point::new(0.0, 0.0)]
        } else {
            placement_candidates(&placed, options)
        };
        let Some(nested) = place_part(part, index, rotations, &candidates, &placed, options) else {
            return Err(NestError::DoesNotFit { part: index });
        };
        placed.push(nested);
    }

    let all_polylines = placed
        .iter()
        .flat_map(|part| part.polylines.iter())
        .cloned()
        .collect::<Vec<_>>();
    let bounds = Bounds::from_polylines(&all_polylines).ok_or(NestError::InvalidMedia)?;
    Ok(NestResult {
        parts: placed,
        width_mm: bounds.width(),
        length_mm: bounds.height(),
    })
}

fn placement_candidates(placed: &[NestedPart], options: NestOptions) -> Vec<Point> {
    let gap = options.gap_mm;
    let mut candidates = vec![Point::new(0.0, 0.0)];
    let point_count: usize = placed
        .iter()
        .flat_map(|part| part.polylines.iter())
        .map(|polyline| polyline.points.len())
        .sum();
    let stride = (point_count / MAX_NEST_CANDIDATES).max(1);
    let mut seen = 0usize;

    for part in placed {
        if let Some(bounds) = Bounds::from_polylines(&part.polylines) {
            candidates.push(Point::new(bounds.max_x + gap, bounds.min_y));
            candidates.push(Point::new(bounds.min_x, bounds.max_y + gap));
        }
        for polyline in &part.polylines {
            for point in &polyline.points {
                if seen.is_multiple_of(stride) {
                    candidates.push(Point::new(point.x + gap, point.y));
                    candidates.push(Point::new(point.x, point.y + gap));
                    candidates.push(Point::new(point.x + gap, point.y + gap));
                    candidates.push(Point::new(point.x - gap, point.y - gap));
                }
                seen += 1;
            }
        }
    }

    candidates.retain(|point| {
        point.x.is_finite()
            && point.y.is_finite()
            && point.x >= -EPSILON_MM
            && point.y >= -EPSILON_MM
            && point.x <= options.media_width_mm + EPSILON_MM
            && point.y <= options.media_length_mm + EPSILON_MM
    });
    candidates.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
    candidates.dedup_by(|a, b| (a.x - b.x).abs() <= EPSILON_MM && (a.y - b.y).abs() <= EPSILON_MM);
    candidates.truncate(MAX_NEST_CANDIDATES);
    if candidates.is_empty() {
        candidates.push(Point::new(0.0, 0.0));
    }
    candidates
}

fn place_part(
    part: &[Polyline],
    index: usize,
    rotations: &[u16],
    candidates: &[Point],
    placed: &[NestedPart],
    options: NestOptions,
) -> Option<NestedPart> {
    for &rotation in rotations {
        let rotated = rotate_part(part, rotation);
        let Some(bounds) = Bounds::from_polylines(&rotated) else {
            continue;
        };
        for candidate in candidates {
            let offset = Point::new(candidate.x - bounds.min_x, candidate.y - bounds.min_y);
            let polylines = shift_part(&rotated, offset);
            let Some(placed_bounds) = Bounds::from_polylines(&polylines) else {
                continue;
            };
            if placed_bounds.min_x < -EPSILON_MM
                || placed_bounds.min_y < -EPSILON_MM
                || placed_bounds.max_x > options.media_width_mm + EPSILON_MM
                || placed_bounds.max_y > options.media_length_mm + EPSILON_MM
            {
                continue;
            }
            if placed
                .iter()
                .any(|other| parts_overlap(&polylines, &other.polylines, options.gap_mm))
            {
                continue;
            }
            return Some(NestedPart {
                input_index: index,
                rotation_degrees: rotation,
                offset,
                polylines,
            });
        }
    }
    None
}

fn rotate_part(part: &[Polyline], rotation_degrees: u16) -> Vec<Polyline> {
    if rotation_degrees == 0 {
        return part.to_vec();
    }
    let (cos, sin) = match rotation_degrees {
        90 => (0.0, 1.0),
        180 => (-1.0, 0.0),
        270 => (0.0, -1.0),
        _ => (1.0, 0.0),
    };
    part.iter()
        .map(|polyline| Polyline {
            points: polyline
                .points
                .iter()
                .map(|point| {
                    Point::new(point.x * cos - point.y * sin, point.x * sin + point.y * cos)
                })
                .collect(),
            closed: polyline.closed,
        })
        .collect()
}

fn shift_part(part: &[Polyline], offset: Point) -> Vec<Polyline> {
    part.iter()
        .map(|polyline| Polyline {
            points: polyline
                .points
                .iter()
                .map(|point| Point::new(point.x + offset.x, point.y + offset.y))
                .collect(),
            closed: polyline.closed,
        })
        .collect()
}

/// Whether two parts overlap or come closer than `gap_mm`.
///
/// Closed contours use even-odd filling: a point inside an odd number of
/// nested contours is material, so a part in the empty centre of a ring is
/// accepted while a part crossing the ring wall is rejected. Open paths
/// still use segment distance.
pub fn parts_overlap(a: &[Polyline], b: &[Polyline], gap_mm: f32) -> bool {
    let (Some(a_bounds), Some(b_bounds)) = (Bounds::from_polylines(a), Bounds::from_polylines(b))
    else {
        return true;
    };
    let clearance = gap_mm.max(0.0).max(EPSILON_MM);
    let expanded = a_bounds.expand(clearance);
    if expanded.max_x < b_bounds.min_x
        || b_bounds.max_x < expanded.min_x
        || expanded.max_y < b_bounds.min_y
        || b_bounds.max_y < expanded.min_y
    {
        return false;
    }

    for polyline in a {
        if polyline
            .points
            .iter()
            .any(|point| material_contains(b, *point))
        {
            return true;
        }
    }
    for polyline in b {
        if polyline
            .points
            .iter()
            .any(|point| material_contains(a, *point))
        {
            return true;
        }
    }

    let a_segments = segments(a);
    let b_segments = segments(b);
    if a_segments.is_empty() || b_segments.is_empty() {
        return false;
    }
    let mut grid = SegmentGrid::new(
        a_bounds.width().max(b_bounds.width()).max(1.0),
        a_bounds.height().max(b_bounds.height()).max(1.0),
        a_segments.len(),
    );
    for (index, &(start, end)) in a_segments.iter().enumerate() {
        grid.insert(index, start, end);
    }
    for &(start, end) in &b_segments {
        let Some(bounds) = segment_bounds(start, end) else {
            continue;
        };
        for index in grid.candidates(bounds.expand(clearance)) {
            let (a_start, a_end) = a_segments[index];
            if segment_distance(a_start, a_end, start, end) + EPSILON_MM < clearance {
                return true;
            }
        }
    }
    false
}

fn material_contains(polylines: &[Polyline], point: Point) -> bool {
    let containing = polylines
        .iter()
        .filter(|polyline| polyline.closed)
        .filter(|polyline| point_in_polygon(point, polyline))
        .count();
    !containing.is_multiple_of(2)
}

fn segments(polylines: &[Polyline]) -> Vec<(Point, Point)> {
    let mut out = Vec::new();
    for polyline in polylines {
        for pair in polyline.points.windows(2) {
            out.push((pair[0], pair[1]));
        }
        if polyline.closed
            && let (Some(first), Some(last)) = (polyline.points.first(), polyline.points.last())
        {
            out.push((*last, *first));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l_shape() -> Vec<Polyline> {
        vec![Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 3.0),
                Point::new(3.0, 3.0),
                Point::new(3.0, 10.0),
                Point::new(0.0, 10.0),
            ],
            closed: true,
        }]
    }

    fn square(size: f32) -> Vec<Polyline> {
        vec![Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(size, 0.0),
                Point::new(size, size),
                Point::new(0.0, size),
            ],
            closed: true,
        }]
    }

    /// A ten-millimetre square with square holes given by `(x, y, size)`.
    ///
    /// The holes keep the outer contour's winding, so these tests exercise
    /// even-odd filling rather than relying on opposite contour directions.
    fn ring_with_holes(holes: &[(f32, f32, f32)]) -> Vec<Polyline> {
        let mut ring = square(10.0);
        for &(x, y, size) in holes {
            ring.push(shift_part(&square(size), Point::new(x, y)).remove(0));
        }
        ring
    }

    #[test]
    fn an_l_shape_nests_a_square_into_its_notch() {
        let options = NestOptions {
            media_width_mm: 10.0,
            media_length_mm: 10.0,
            gap_mm: 0.5,
            rotate: false,
        };
        let result = nest_parts(&[l_shape(), square(3.0)], options).expect("nesting should fit");

        let bounds = Bounds::from_polylines(&result.parts[1].polylines).expect("square bounds");
        assert!((bounds.min_x - 3.5).abs() < 1e-4, "{bounds:?}");
        assert!((bounds.min_y - 3.5).abs() < 1e-4, "{bounds:?}");
        assert!(!parts_overlap(
            &result.parts[0].polylines,
            &result.parts[1].polylines,
            0.5
        ));
    }

    #[test]
    fn true_shape_collision_ignores_the_empty_bounding_box_corner() {
        let notched = shift_part(&square(3.0), Point::new(3.5, 3.5));

        assert!(!parts_overlap(&l_shape(), &notched, 0.5));
        let overlapping = shift_part(&square(3.0), Point::new(1.0, 1.0));
        assert!(parts_overlap(&l_shape(), &overlapping, 0.5));
        assert!(parts_overlap(&l_shape(), &l_shape(), 0.0));
    }

    #[test]
    fn two_parts_fit_inside_a_copy_envelope_with_nesting() {
        let part = vec![Polyline {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(4.0, 0.0),
                Point::new(4.0, 2.0),
                Point::new(0.0, 2.0),
            ],
            closed: true,
        }];
        let options = NestOptions {
            media_width_mm: 5.0,
            media_length_mm: 5.0,
            gap_mm: 0.5,
            rotate: true,
        };
        let result = nest_copies(&part, 2, options).expect("rotated copies should fit");

        assert_eq!(result.parts.len(), 2);
        assert!(result.width_mm <= 5.0 + 1e-4);
        assert!(result.length_mm <= 5.0 + 1e-4);
    }

    #[test]
    fn a_square_nests_inside_a_ring_hole() {
        let ring = vec![
            square(10.0).remove(0),
            Polyline {
                points: vec![
                    Point::new(3.0, 3.0),
                    Point::new(3.0, 7.0),
                    Point::new(7.0, 7.0),
                    Point::new(7.0, 3.0),
                ],
                closed: true,
            },
        ];
        let options = NestOptions {
            media_width_mm: 10.0,
            media_length_mm: 10.0,
            gap_mm: 0.5,
            rotate: false,
        };
        let result = nest_parts(&[ring, square(3.0)], options).expect("the hole fits the square");

        let bounds = Bounds::from_polylines(&result.parts[1].polylines).expect("square bounds");
        assert!((bounds.min_x - 3.5).abs() < 1e-4, "{bounds:?}");
        assert!((bounds.min_y - 3.5).abs() < 1e-4, "{bounds:?}");
    }

    #[test]
    fn a_ring_hole_is_not_material_but_its_wall_is() {
        let ring = vec![
            square(10.0).remove(0),
            Polyline {
                points: vec![
                    Point::new(3.0, 3.0),
                    Point::new(3.0, 7.0),
                    Point::new(7.0, 7.0),
                    Point::new(7.0, 3.0),
                ],
                closed: true,
            },
        ];
        let inside_hole = shift_part(&square(3.0), Point::new(3.5, 3.5));
        let on_wall = shift_part(&square(3.0), Point::new(1.0, 1.0));

        assert!(!parts_overlap(&ring, &inside_hole, 0.5));
        assert!(parts_overlap(&ring, &on_wall, 0.5));
    }

    #[test]
    fn a_part_too_large_to_pass_through_a_ring_hole_is_reported() {
        let ring = ring_with_holes(&[(3.0, 3.0, 4.0)]);
        let options = NestOptions {
            media_width_mm: 10.0,
            media_length_mm: 10.0,
            gap_mm: 0.5,
            rotate: true,
        };

        let error = nest_parts(&[ring, square(5.0)], options)
            .expect_err("a five-millimetre square cannot pass a four-millimetre hole");

        assert_eq!(error, NestError::DoesNotFit { part: 1 });
    }

    #[test]
    fn a_ring_hole_with_the_same_winding_still_fills_even_odd() {
        let ring = ring_with_holes(&[(3.0, 3.0, 4.0)]);
        let inside_hole = shift_part(&square(2.0), Point::new(4.0, 4.0));
        let on_the_wall = shift_part(&square(2.0), Point::new(0.5, 0.5));

        assert!(!material_contains(&ring, Point::new(5.0, 5.0)));
        assert!(!parts_overlap(&ring, &inside_hole, 0.25));
        assert!(parts_overlap(&ring, &on_the_wall, 0.25));
    }

    #[test]
    fn multiple_ring_holes_fill_by_even_odd_parity() {
        let ring = ring_with_holes(&[(1.0, 1.0, 2.0), (6.0, 6.0, 2.0)]);
        let in_first_hole = shift_part(&square(1.0), Point::new(1.5, 1.5));
        let in_second_hole = shift_part(&square(1.0), Point::new(6.5, 6.5));
        let between_holes = shift_part(&square(1.0), Point::new(4.0, 4.0));

        assert!(!material_contains(&ring, Point::new(2.0, 2.0)));
        assert!(!material_contains(&ring, Point::new(7.0, 7.0)));
        assert!(material_contains(&ring, Point::new(4.5, 4.5)));
        assert!(!parts_overlap(&ring, &in_first_hole, 0.25));
        assert!(!parts_overlap(&ring, &in_second_hole, 0.25));
        assert!(parts_overlap(&ring, &between_holes, 0.25));
    }

    #[test]
    fn a_part_cannot_touch_a_ring_hole_boundary() {
        let ring = ring_with_holes(&[(3.0, 3.0, 4.0)]);
        let fills_the_hole = shift_part(&square(3.0), Point::new(3.0, 3.0));
        let spans_the_hole_wall = shift_part(&square(3.0), Point::new(2.5, 3.5));

        assert!(parts_overlap(&ring, &fills_the_hole, 0.5));
        assert!(parts_overlap(&ring, &spans_the_hole_wall, 0.5));
    }

    #[test]
    fn a_part_that_cannot_fit_is_reported() {
        let options = NestOptions {
            media_width_mm: 2.0,
            media_length_mm: 2.0,
            gap_mm: 0.0,
            rotate: true,
        };

        let error = nest_copies(&square(3.0), 1, options).expect_err("the square is too large");

        assert_eq!(error, NestError::DoesNotFit { part: 0 });
    }
}
