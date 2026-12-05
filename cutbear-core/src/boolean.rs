//! Boolean operations for closed cut paths.
//!
//! Weld, Subtract, Intersect, and Exclude are built from a planar arrangement
//! of every input contour. Each input segment is split at every contact with
//! another segment, including collinear overlaps and T-junctions, the split
//! vertices are welded within [`WELD_TOLERANCE_MM`], and duplicate undirected
//! edges are collapsed. Each resulting edge is then classified by sampling a
//! point just left and just right of its midpoint.
//!
//! A sample point is inside a group of contours when the nonzero winding
//! number of that group is nonzero. This is what lets the same code handle a
//! simple square, a hole drawn as a reverse-oriented contour (outer
//! counter-clockwise and inner clockwise), and a self-intersecting contour,
//! where the doubly wound region counts as inside. For a hole to survive a
//! Weld, its contour must run opposite to the contour that contains it.
//!
//! An edge is kept only when its two sides disagree about being inside the
//! result, and it is oriented so the inside is on its left. That means an
//! edge between two kept faces is never emitted, so welded letters that share
//! a long edge are cut once instead of twice. The kept edges are chained into
//! closed loops with the sharpest left turn at each vertex, which separates
//! contours that touch at a single point instead of merging them into a
//! figure eight.
//!
//! Straight vertices that splitting introduced are removed from the output, so
//! two rectangles welded along a shared edge come back as the four corners of
//! one rectangle rather than six vertices.
//!
//! The operation fails closed. When the artwork is above the segment limit,
//! or the kept edges cannot all be chained into closed loops, it returns no
//! geometry with a warning instead of an incomplete outline. The production
//! pipeline then keeps the unmerged paths, so a refused Weld never drops
//! part of a job.

use std::collections::{HashMap, HashSet};

use crate::geometry::{EPSILON_MM, distance};
use crate::model::{Point, Polyline};

/// Distance within which computed intersection points become one vertex, in
/// millimetres. This is far below any cutter's resolution.
const WELD_TOLERANCE_MM: f32 = 1.0e-4;

/// Distance within which a point is treated as lying on a segment, in
/// millimetres.
const ON_SEGMENT_MM: f32 = 1.0e-3;

/// Largest total segment count accepted by one operation. The arrangement is
/// quadratic in the segment count, so the limit keeps a pathological file
/// from stalling the workspace.
const MAX_SEGMENTS: usize = 8_000;

/// Largest number of split points a single input segment may collect.
const MAX_SPLITS: usize = 4_096;

/// A Boolean operation over closed contours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BooleanOp {
    /// Union: keep the area covered by the subject or the operand. This is
    /// the operation that joins script and cursive letters into one contour.
    Weld,
    /// Difference: keep the subject area that the operand does not cover.
    Subtract,
    /// Intersection: keep only the area covered by both the subject and the
    /// operand.
    Intersect,
    /// Symmetric difference: keep the area covered by exactly one side.
    Exclude,
}

impl BooleanOp {
    /// Short label for the UI and CLI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Weld => "Weld",
            Self::Subtract => "Subtract",
            Self::Intersect => "Intersect",
            Self::Exclude => "Exclude",
        }
    }
}

/// The result of one Boolean operation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BooleanResult {
    /// Closed contours of the result in cutter millimetres. Holes are separate
    /// contours, not subpaths with an opposite direction requirement.
    pub polylines: Vec<Polyline>,
    /// Reasons input could not be combined, such as ignored open paths or a
    /// segment count above the arrangement limit.
    pub warnings: Vec<String>,
}

/// Applies `op` to closed contours in `subject` and `operand`.
///
/// Open contours and contours with fewer than three points are ignored and
/// reported once in [`BooleanResult::warnings`]. The result is deterministic
/// for the same input.
pub fn boolean(op: BooleanOp, subject: &[Polyline], operand: &[Polyline]) -> BooleanResult {
    let mut result = BooleanResult::default();
    let mut ignored = 0usize;
    let subject_polygons = closed_polygons(subject, &mut ignored);
    let operand_polygons = closed_polygons(operand, &mut ignored);
    if ignored > 0 {
        result.warnings.push(format!(
            "{ignored} open or short path(s) were ignored; only closed contours with three or more points can be combined"
        ));
    }
    if subject_polygons.is_empty() && operand_polygons.is_empty() {
        return result;
    }

    let mut segments: Vec<(Point, Point)> = Vec::new();
    for polygon in subject_polygons.iter().chain(operand_polygons.iter()) {
        for index in 0..polygon.len() {
            let a = polygon[index];
            let b = polygon[(index + 1) % polygon.len()];
            if distance(a, b) > EPSILON_MM {
                segments.push((a, b));
            }
        }
    }
    if segments.len() > MAX_SEGMENTS {
        result.warnings.push(format!(
            "The artwork has {} segments, above the {MAX_SEGMENTS} segment boolean limit",
            segments.len()
        ));
        return result;
    }

    let mut splits: Vec<Vec<Point>> = segments.iter().map(|&(a, b)| vec![a, b]).collect();
    for first in 0..segments.len() {
        for second in first + 1..segments.len() {
            let (a, b) = segments[first];
            let (c, d) = segments[second];
            if !bounds_touch(a, b, c, d) {
                continue;
            }
            for point in segment_contacts(a, b, c, d) {
                if splits[first].len() < MAX_SPLITS {
                    splits[first].push(point);
                }
                if splits[second].len() < MAX_SPLITS {
                    splits[second].push(point);
                }
            }
        }
    }

    let mut vertices: Vec<Point> = Vec::new();
    let mut vertex_keys: HashMap<(i64, i64), usize> = HashMap::new();
    let mut edges: Vec<(usize, usize)> = Vec::new();
    let mut edge_keys: HashSet<(usize, usize)> = HashSet::new();
    for (index, segment) in segments.iter().enumerate() {
        let ordered = ordered_splits(*segment, std::mem::take(&mut splits[index]));
        for pair in ordered.windows(2) {
            if distance(pair[0], pair[1]) <= EPSILON_MM {
                continue;
            }
            let u = vertex_index(pair[0], &mut vertices, &mut vertex_keys);
            let v = vertex_index(pair[1], &mut vertices, &mut vertex_keys);
            if u != v && edge_keys.insert((u.min(v), u.max(v))) {
                edges.push((u, v));
            }
        }
    }

    let mut kept: Vec<(usize, usize)> = Vec::new();
    for &(u, v) in &edges {
        let a = vertices[u];
        let b = vertices[v];
        let Some(direction) = unit(a, b) else {
            continue;
        };
        let offset = (distance(a, b) * 1.0e-3).clamp(1.0e-3, 0.05);
        let midpoint = Point::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5);
        let left = Point::new(
            midpoint.x - direction.y * offset,
            midpoint.y + direction.x * offset,
        );
        let right = Point::new(
            midpoint.x + direction.y * offset,
            midpoint.y - direction.x * offset,
        );
        let left_inside = keeps(
            op,
            inside(left, &subject_polygons),
            inside(left, &operand_polygons),
        );
        let right_inside = keeps(
            op,
            inside(right, &subject_polygons),
            inside(right, &operand_polygons),
        );
        if left_inside != right_inside {
            if left_inside {
                kept.push((u, v));
            } else {
                kept.push((v, u));
            }
        }
    }

    let (loops, complete) = chained_loops(&kept, &vertices);
    if !complete {
        result.warnings.push(
            "The weld could not close every boundary loop, so the paths were left unmerged"
                .to_string(),
        );
        return result;
    }
    for points in loops {
        let cleaned = remove_collinear(&points);
        if cleaned.len() >= 3 {
            result.polylines.push(Polyline {
                points: cleaned,
                closed: true,
            });
        }
    }
    result
}

fn closed_polygons(paths: &[Polyline], ignored: &mut usize) -> Vec<Vec<Point>> {
    let mut polygons = Vec::new();
    for path in paths {
        if path.closed && path.points.len() >= 3 {
            polygons.push(path.points.clone());
        } else {
            *ignored += 1;
        }
    }
    polygons
}

fn keeps(op: BooleanOp, in_subject: bool, in_operand: bool) -> bool {
    match op {
        BooleanOp::Weld => in_subject || in_operand,
        BooleanOp::Subtract => in_subject && !in_operand,
        BooleanOp::Intersect => in_subject && in_operand,
        BooleanOp::Exclude => in_subject != in_operand,
    }
}

/// Nonzero winding test for a group of contours. Holes are contours whose
/// winding cancels the contour that contains them.
fn inside(point: Point, polygons: &[Vec<Point>]) -> bool {
    let winding: i32 = polygons
        .iter()
        .map(|polygon| winding_number(point, polygon))
        .sum();
    winding != 0
}

fn winding_number(point: Point, polygon: &[Point]) -> i32 {
    let mut winding = 0i32;
    for index in 0..polygon.len() {
        let a = polygon[index];
        let b = polygon[(index + 1) % polygon.len()];
        let ab = Point::new(b.x - a.x, b.y - a.y);
        let ap = Point::new(point.x - a.x, point.y - a.y);
        if a.y <= point.y {
            if b.y > point.y && cross(ab, ap) > 0.0 {
                winding += 1;
            }
        } else if b.y <= point.y && cross(ab, ap) < 0.0 {
            winding -= 1;
        }
    }
    winding
}

/// All points where two segments touch, cross, or overlap.
fn segment_contacts(a: Point, b: Point, c: Point, d: Point) -> Vec<Point> {
    let mut contacts = Vec::new();
    let ab = Point::new(b.x - a.x, b.y - a.y);
    let cd = Point::new(d.x - c.x, d.y - c.y);
    let length_ab = (ab.x * ab.x + ab.y * ab.y).sqrt();
    let length_cd = (cd.x * cd.x + cd.y * cd.y).sqrt();
    if length_ab <= EPSILON_MM || length_cd <= EPSILON_MM {
        return contacts;
    }
    let ac = Point::new(c.x - a.x, c.y - a.y);
    let denominator = cross(ab, cd);
    if denominator.abs() > length_ab * length_cd * 1.0e-9 {
        let t = cross(ac, cd) / denominator;
        let u = cross(ac, ab) / denominator;
        let tolerance_t = ON_SEGMENT_MM / length_ab;
        let tolerance_u = ON_SEGMENT_MM / length_cd;
        if t >= -tolerance_t
            && t <= 1.0 + tolerance_t
            && u >= -tolerance_u
            && u <= 1.0 + tolerance_u
        {
            let t = t.clamp(0.0, 1.0);
            contacts.push(Point::new(a.x + ab.x * t, a.y + ab.y * t));
        }
        return contacts;
    }

    // Parallel. Only a collinear pair can touch, and a collinear pair may
    // overlap along any part of either segment.
    if (cross(ac, ab) / length_ab).abs() > ON_SEGMENT_MM {
        return contacts;
    }
    let length_squared = length_ab * length_ab;
    let start_t = dot(ac, ab) / length_squared;
    let end_t = start_t + dot(cd, ab) / length_squared;
    let min_t = start_t.min(end_t);
    let max_t = start_t.max(end_t);
    if max_t < 0.0 || min_t > 1.0 {
        return contacts;
    }
    let start = min_t.max(0.0);
    let end = max_t.min(1.0);
    if end < start {
        return contacts;
    }
    contacts.push(Point::new(a.x + ab.x * start, a.y + ab.y * start));
    contacts.push(Point::new(a.x + ab.x * end, a.y + ab.y * end));
    contacts
}

fn bounds_touch(a: Point, b: Point, c: Point, d: Point) -> bool {
    let margin = ON_SEGMENT_MM;
    a.x.min(b.x) - margin <= c.x.max(d.x)
        && c.x.min(d.x) - margin <= a.x.max(b.x)
        && a.y.min(b.y) - margin <= c.y.max(d.y)
        && c.y.min(d.y) - margin <= a.y.max(b.y)
}

/// Orders split points along a segment, snaps them onto the segment, and
/// removes points that duplicate a neighbour within the weld tolerance.
fn ordered_splits(segment: (Point, Point), splits: Vec<Point>) -> Vec<Point> {
    let (a, b) = segment;
    let direction = Point::new(b.x - a.x, b.y - a.y);
    let length_squared = dot(direction, direction);
    if length_squared <= EPSILON_MM * EPSILON_MM {
        return vec![a, b];
    }
    let mut ordered = splits;
    for point in ordered.iter_mut() {
        let offset = Point::new(point.x - a.x, point.y - a.y);
        let t = (dot(offset, direction) / length_squared).clamp(0.0, 1.0);
        *point = Point::new(a.x + direction.x * t, a.y + direction.y * t);
    }
    ordered.sort_by(|first, second| {
        let first_offset = Point::new(first.x - a.x, first.y - a.y);
        let second_offset = Point::new(second.x - a.x, second.y - a.y);
        dot(first_offset, direction).total_cmp(&dot(second_offset, direction))
    });
    ordered.dedup_by(|first, second| distance(*first, *second) <= WELD_TOLERANCE_MM);
    ordered
}

fn vertex_index(
    point: Point,
    vertices: &mut Vec<Point>,
    keys: &mut HashMap<(i64, i64), usize>,
) -> usize {
    let key = (
        (point.x / WELD_TOLERANCE_MM).round() as i64,
        (point.y / WELD_TOLERANCE_MM).round() as i64,
    );
    if let Some(&index) = keys.get(&key) {
        return index;
    }
    let index = vertices.len();
    vertices.push(point);
    keys.insert(key, index);
    index
}

/// Chains oriented edges into closed loops, taking the sharpest left turn at
/// each vertex so contours that touch at one point stay separate.
fn chained_loops(kept: &[(usize, usize)], vertices: &[Point]) -> (Vec<Vec<Point>>, bool) {
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); vertices.len()];
    for (index, &(u, _)) in kept.iter().enumerate() {
        outgoing[u].push(index);
    }
    let mut used = vec![false; kept.len()];
    let mut loops = Vec::new();
    let mut complete = true;
    for start in 0..kept.len() {
        if used[start] {
            continue;
        }
        let mut points = Vec::new();
        let mut current = start;
        let mut closed = false;
        for _ in 0..=kept.len() {
            used[current] = true;
            let (u, v) = kept[current];
            points.push(vertices[u]);
            let Some(direction) = unit(vertices[u], vertices[v]) else {
                break;
            };
            let mut best: Option<(usize, f32)> = None;
            for &candidate in &outgoing[v] {
                let (next_u, next_v) = kept[candidate];
                let Some(next_direction) = unit(vertices[next_u], vertices[next_v]) else {
                    continue;
                };
                let turn = cross(direction, next_direction).atan2(dot(direction, next_direction));
                let better = match best {
                    None => true,
                    Some((best_index, best_turn)) => {
                        turn > best_turn + 1.0e-9
                            || ((turn - best_turn).abs() <= 1.0e-9 && candidate < best_index)
                    }
                };
                if better {
                    best = Some((candidate, turn));
                }
            }
            let Some((next, _)) = best else {
                break;
            };
            if next == start {
                closed = true;
                break;
            }
            if used[next] {
                break;
            }
            current = next;
        }
        if closed && points.len() >= 3 {
            loops.push(points);
        }
        if !closed {
            complete = false;
        }
    }
    complete = complete && used.iter().all(|&edge| edge);
    (loops, complete)
}

/// Removes vertices that splitting introduced on a straight run.
fn remove_collinear(points: &[Point]) -> Vec<Point> {
    let count = points.len();
    if count < 4 {
        return points.to_vec();
    }
    let mut out = Vec::with_capacity(count);
    for index in 0..count {
        let previous = points[(index + count - 1) % count];
        let current = points[index];
        let next = points[(index + 1) % count];
        let before = Point::new(current.x - previous.x, current.y - previous.y);
        let after = Point::new(next.x - current.x, next.y - current.y);
        let lengths = (dot(before, before) * dot(after, after)).sqrt();
        let straight = lengths > 0.0
            && cross(before, after).abs() <= lengths * 1.0e-4
            && dot(before, after) > 0.0;
        if !straight {
            out.push(current);
        }
    }
    if out.len() < 3 { points.to_vec() } else { out }
}

fn unit(from: Point, to: Point) -> Option<Point> {
    let direction = Point::new(to.x - from.x, to.y - from.y);
    let length = (direction.x * direction.x + direction.y * direction.y).sqrt();
    if length <= EPSILON_MM {
        None
    } else {
        Some(Point::new(direction.x / length, direction.y / length))
    }
}

fn cross(first: Point, second: Point) -> f32 {
    first.x * second.y - first.y * second.x
}

fn dot(first: Point, second: Point) -> f32 {
    first.x * second.x + first.y * second.y
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rectangle(min_x: f32, min_y: f32, width: f32, height: f32) -> Polyline {
        Polyline {
            points: vec![
                Point::new(min_x, min_y),
                Point::new(min_x + width, min_y),
                Point::new(min_x + width, min_y + height),
                Point::new(min_x, min_y + height),
            ],
            closed: true,
        }
    }

    fn reversed(polyline: &Polyline) -> Polyline {
        let mut points = polyline.points.clone();
        points.reverse();
        Polyline {
            points,
            closed: polyline.closed,
        }
    }

    fn same_vertices(path: &Polyline, expected: &[(f32, f32)]) -> bool {
        path.points.len() == expected.len()
            && expected.iter().all(|(x, y)| {
                path.points
                    .iter()
                    .any(|point| (point.x - x).abs() <= 1.0e-3 && (point.y - y).abs() <= 1.0e-3)
            })
    }

    fn assert_vertices(path: &Polyline, expected: &[(f32, f32)]) {
        assert!(
            same_vertices(path, expected),
            "expected vertices {expected:?}, got {:?}",
            path.points
        );
    }

    fn assert_any_vertices(paths: &[Polyline], expected: &[(f32, f32)]) {
        assert!(
            paths.iter().any(|path| same_vertices(path, expected)),
            "no path matches {expected:?}; got {:?}",
            paths
                .iter()
                .map(|path| path.points.clone())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn two_overlapping_squares_weld_into_one_outline() {
        let result = boolean(
            BooleanOp::Weld,
            &[rectangle(0.0, 0.0, 10.0, 10.0)],
            &[rectangle(5.0, 5.0, 10.0, 10.0)],
        );
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert_eq!(result.polylines.len(), 1);
        assert_vertices(
            &result.polylines[0],
            &[
                (0.0, 0.0),
                (10.0, 0.0),
                (10.0, 5.0),
                (15.0, 5.0),
                (15.0, 15.0),
                (5.0, 15.0),
                (5.0, 10.0),
                (0.0, 10.0),
            ],
        );
    }

    #[test]
    fn disjoint_squares_weld_into_two_paths() {
        let result = boolean(
            BooleanOp::Weld,
            &[rectangle(0.0, 0.0, 10.0, 10.0)],
            &[rectangle(20.0, 0.0, 10.0, 10.0)],
        );
        assert_eq!(result.polylines.len(), 2);
        for path in &result.polylines {
            assert!(path.closed);
            assert_eq!(path.points.len(), 4);
        }
    }

    #[test]
    fn a_reverse_oriented_inner_contour_stays_a_hole() {
        let outer = rectangle(0.0, 0.0, 30.0, 30.0);
        let hole = reversed(&rectangle(10.0, 10.0, 10.0, 10.0));
        let result = boolean(BooleanOp::Weld, &[outer, hole], &[]);
        assert_eq!(result.polylines.len(), 2, "{:?}", result.polylines);
        assert!(result.polylines.iter().any(|path| {
            path.points
                .iter()
                .any(|point| point.x == 0.0 && point.y == 0.0)
        }));
        assert!(result.polylines.iter().any(|path| {
            path.points
                .iter()
                .any(|point| point.x == 10.0 && point.y == 10.0)
        }));
    }

    #[test]
    fn subtract_leaves_the_operand_contour_as_a_hole() {
        let result = boolean(
            BooleanOp::Subtract,
            &[rectangle(0.0, 0.0, 30.0, 30.0)],
            &[rectangle(10.0, 10.0, 10.0, 10.0)],
        );
        assert_eq!(result.polylines.len(), 2, "{:?}", result.polylines);
        let hole = result
            .polylines
            .iter()
            .find(|path| {
                path.points
                    .iter()
                    .any(|point| point.x == 10.0 && point.y == 10.0)
            })
            .expect("the operand boundary is part of the result");
        assert_vertices(
            hole,
            &[(10.0, 10.0), (20.0, 10.0), (20.0, 20.0), (10.0, 20.0)],
        );
    }

    #[test]
    fn intersect_keeps_the_overlap_rectangle() {
        let result = boolean(
            BooleanOp::Intersect,
            &[rectangle(0.0, 0.0, 10.0, 10.0)],
            &[rectangle(5.0, 5.0, 10.0, 5.0)],
        );
        assert_eq!(result.polylines.len(), 1, "{:?}", result.polylines);
        assert_vertices(
            &result.polylines[0],
            &[(5.0, 5.0), (10.0, 5.0), (10.0, 10.0), (5.0, 10.0)],
        );
    }

    #[test]
    fn exclude_removes_the_overlap_from_both_squares() {
        let result = boolean(
            BooleanOp::Exclude,
            &[rectangle(0.0, 0.0, 10.0, 10.0)],
            &[rectangle(5.0, 5.0, 10.0, 10.0)],
        );
        assert_eq!(result.polylines.len(), 2, "{:?}", result.polylines);
        // Removing the overlap leaves the subject-only and operand-only
        // L-shapes. They meet at the two overlap corners that sit on the
        // union outline, (10, 5) and (5, 10), so they stay separate loops
        // rather than an outer contour with a hole.
        assert_any_vertices(
            &result.polylines,
            &[
                (0.0, 0.0),
                (10.0, 0.0),
                (10.0, 5.0),
                (5.0, 5.0),
                (5.0, 10.0),
                (0.0, 10.0),
            ],
        );
        assert_any_vertices(
            &result.polylines,
            &[
                (10.0, 10.0),
                (10.0, 5.0),
                (15.0, 5.0),
                (15.0, 15.0),
                (5.0, 15.0),
                (5.0, 10.0),
            ],
        );
    }

    #[test]
    fn squares_sharing_an_edge_weld_without_a_doubled_edge() {
        let result = boolean(
            BooleanOp::Weld,
            &[rectangle(0.0, 0.0, 10.0, 10.0)],
            &[rectangle(10.0, 0.0, 10.0, 10.0)],
        );
        assert_eq!(result.polylines.len(), 1, "{:?}", result.polylines);
        assert_vertices(
            &result.polylines[0],
            &[(0.0, 0.0), (20.0, 0.0), (20.0, 10.0), (0.0, 10.0)],
        );
    }

    #[test]
    fn nested_squares_weld_to_the_outer_square() {
        let result = boolean(
            BooleanOp::Weld,
            &[
                rectangle(0.0, 0.0, 30.0, 30.0),
                rectangle(10.0, 10.0, 10.0, 10.0),
            ],
            &[],
        );
        assert_eq!(result.polylines.len(), 1, "{:?}", result.polylines);
        assert_vertices(
            &result.polylines[0],
            &[(0.0, 0.0), (30.0, 0.0), (30.0, 30.0), (0.0, 30.0)],
        );
    }

    #[test]
    fn open_paths_are_ignored_with_a_warning() {
        let open = Polyline {
            points: vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)],
            closed: false,
        };
        let result = boolean(BooleanOp::Weld, &[open], &[]);
        assert_eq!(result.warnings.len(), 1);
        assert!(result.polylines.is_empty());
    }

    #[test]
    fn a_cutter_with_no_geometry_leaves_the_subject_unchanged() {
        let result = boolean(
            BooleanOp::Subtract,
            &[rectangle(0.0, 0.0, 10.0, 10.0)],
            &[rectangle(20.0, 0.0, 10.0, 10.0)],
        );
        assert_eq!(result.polylines.len(), 1);
        assert_vertices(
            &result.polylines[0],
            &[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)],
        );
    }

    fn ring(min_x: f32, min_y: f32, size: f32, wall: f32) -> Vec<Polyline> {
        vec![
            rectangle(min_x, min_y, size, size),
            reversed(&rectangle(
                min_x + wall,
                min_y + wall,
                size - 2.0 * wall,
                size - 2.0 * wall,
            )),
        ]
    }

    fn signed_area(path: &Polyline) -> f32 {
        let count = path.points.len();
        let mut sum = 0.0;
        for index in 0..count {
            let a = path.points[index];
            let b = path.points[(index + 1) % count];
            sum += a.x * b.y - b.x * a.y;
        }
        sum * 0.5
    }

    fn covers(paths: &[Polyline], x: f32, y: f32) -> bool {
        let polygons: Vec<Vec<Point>> = paths.iter().map(|path| path.points.clone()).collect();
        inside(Point::new(x, y), &polygons)
    }

    #[test]
    fn welding_a_ring_to_an_overlapping_bar_keeps_the_counter() {
        let mut paths = ring(0.0, 0.0, 20.0, 6.0);
        paths.push(rectangle(12.0, 4.0, 12.0, 12.0));
        let result = boolean(BooleanOp::Weld, &paths, &[]);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert_eq!(result.polylines.len(), 2, "{:?}", result.polylines);
        assert!(covers(&result.polylines, 3.0, 3.0), "the ring stays solid");
        assert!(covers(&result.polylines, 13.0, 8.0), "the bar is solid");
        assert!(
            !covers(&result.polylines, 8.0, 8.0),
            "the visible counter stays a hole"
        );
        let areas: Vec<f32> = result.polylines.iter().map(signed_area).collect();
        assert!(
            areas.iter().any(|&area| area < 0.0),
            "the hole winds opposite the outer contour: {areas:?}"
        );
        assert!(areas.iter().any(|&area| area > 0.0), "{areas:?}");
    }

    #[test]
    fn welding_overlapping_rings_keeps_the_visible_counters() {
        let mut paths = ring(0.0, 0.0, 20.0, 6.0);
        paths.extend(ring(10.0, 0.0, 20.0, 6.0));
        let result = boolean(BooleanOp::Weld, &paths, &[]);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert_eq!(result.polylines.len(), 3, "{:?}", result.polylines);
        assert!(
            !covers(&result.polylines, 8.0, 10.0),
            "the first counter stays open"
        );
        assert!(
            !covers(&result.polylines, 22.0, 10.0),
            "the visible part of the second counter stays open"
        );
        assert!(
            covers(&result.polylines, 12.5, 10.0),
            "the overlap is solid"
        );
    }

    #[test]
    fn squares_sharing_part_of_an_edge_weld_without_a_step() {
        let result = boolean(
            BooleanOp::Weld,
            &[rectangle(0.0, 0.0, 10.0, 10.0)],
            &[rectangle(10.0, 2.0, 10.0, 6.0)],
        );
        assert_eq!(result.polylines.len(), 1, "{:?}", result.polylines);
        assert_vertices(
            &result.polylines[0],
            &[
                (0.0, 0.0),
                (10.0, 0.0),
                (10.0, 2.0),
                (20.0, 2.0),
                (20.0, 8.0),
                (10.0, 8.0),
                (10.0, 10.0),
                (0.0, 10.0),
            ],
        );
    }

    #[test]
    fn coincident_contours_weld_to_one_contour() {
        let square = rectangle(0.0, 0.0, 10.0, 10.0);
        let result = boolean(
            BooleanOp::Weld,
            std::slice::from_ref(&square),
            std::slice::from_ref(&square),
        );
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert_eq!(result.polylines.len(), 1, "{:?}", result.polylines);
        assert_vertices(
            &result.polylines[0],
            &[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)],
        );
    }

    #[test]
    fn letters_touching_at_one_corner_stay_separate_loops() {
        let result = boolean(
            BooleanOp::Weld,
            &[rectangle(0.0, 0.0, 10.0, 10.0)],
            &[rectangle(10.0, 10.0, 10.0, 10.0)],
        );
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert_eq!(result.polylines.len(), 2, "{:?}", result.polylines);
        for path in &result.polylines {
            assert_eq!(path.points.len(), 4, "{:?}", path.points);
        }
    }

    #[test]
    fn artwork_above_the_segment_limit_is_left_unwelded() {
        let subject = Polyline {
            points: (0..8_001)
                .map(|index| Point::new(index as f32, (index % 2) as f32))
                .collect(),
            closed: true,
        };
        let result = boolean(BooleanOp::Weld, &[subject], &[]);
        assert!(
            result.polylines.is_empty(),
            "a refused weld must not return partial geometry: {:?}",
            result.polylines
        );
        assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
        assert!(result.warnings[0].contains("8001"), "{:?}", result.warnings);
        assert!(result.warnings[0].contains("8000"), "{:?}", result.warnings);
    }

    #[test]
    fn an_unclosed_chain_is_reported_as_incomplete() {
        let vertices = [
            Point::new(0.0, 0.0),
            Point::new(10.0, 0.0),
            Point::new(10.0, 10.0),
        ];
        let (loops, complete) = chained_loops(&[(0, 1), (1, 2)], &vertices);
        assert!(!complete);
        assert!(loops.is_empty());

        let square = [
            Point::new(0.0, 0.0),
            Point::new(10.0, 0.0),
            Point::new(10.0, 10.0),
            Point::new(0.0, 10.0),
        ];
        let (loops, complete) = chained_loops(&[(0, 1), (1, 2), (2, 3), (3, 0)], &square);
        assert!(complete);
        assert_eq!(loops.len(), 1);
    }

    #[test]
    fn operation_labels_match_the_reported_names() {
        assert_eq!(BooleanOp::Weld.label(), "Weld");
        assert_eq!(BooleanOp::Subtract.label(), "Subtract");
        assert_eq!(BooleanOp::Intersect.label(), "Intersect");
        assert_eq!(BooleanOp::Exclude.label(), "Exclude");
    }
}
