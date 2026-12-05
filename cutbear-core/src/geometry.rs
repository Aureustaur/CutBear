//! Geometry primitives shared by the production pipeline.

use std::collections::HashMap;

use crate::model::{Point, Polyline};

/// Distance below which two cutter points are treated as the same point, in
/// millimetres.
pub const EPSILON_MM: f32 = 1.0e-4;

/// Perpendicular distance below which a point counts as lying on a segment, in
/// millimetres. Orientation tests compare a cross product, whose units are
/// square millimetres, so this value is multiplied by the segment length
/// before the comparison.
pub const ON_SEGMENT_MM: f32 = 1.0e-3;

/// An axis-aligned rectangle in cutter millimetres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    /// Left edge.
    pub min_x: f32,
    /// Bottom edge.
    pub min_y: f32,
    /// Right edge.
    pub max_x: f32,
    /// Top edge.
    pub max_y: f32,
}

impl Bounds {
    /// Builds bounds from a point iterator, returning `None` when it is empty
    /// or any coordinate is not finite.
    pub fn from_points(points: impl IntoIterator<Item = Point>) -> Option<Self> {
        let mut bounds: Option<Self> = None;
        for point in points {
            if !point.x.is_finite() || !point.y.is_finite() {
                return None;
            }
            bounds = Some(match bounds {
                None => Self {
                    min_x: point.x,
                    min_y: point.y,
                    max_x: point.x,
                    max_y: point.y,
                },
                Some(mut bounds) => {
                    bounds.min_x = bounds.min_x.min(point.x);
                    bounds.min_y = bounds.min_y.min(point.y);
                    bounds.max_x = bounds.max_x.max(point.x);
                    bounds.max_y = bounds.max_y.max(point.y);
                    bounds
                }
            });
        }
        bounds
    }

    /// Builds bounds around every point in every polyline.
    pub fn from_polylines(polylines: &[Polyline]) -> Option<Self> {
        Self::from_points(
            polylines
                .iter()
                .flat_map(|polyline| polyline.points.iter().copied()),
        )
    }

    /// Width in millimetres.
    pub fn width(self) -> f32 {
        self.max_x - self.min_x
    }

    /// Height in millimetres.
    pub fn height(self) -> f32 {
        self.max_y - self.min_y
    }

    /// Centre point.
    pub fn center(self) -> Point {
        Point::new(
            (self.min_x + self.max_x) * 0.5,
            (self.min_y + self.max_y) * 0.5,
        )
    }

    /// Expands every edge by `margin_mm`.
    pub fn expand(self, margin_mm: f32) -> Self {
        let margin = margin_mm.max(0.0);
        Self {
            min_x: self.min_x - margin,
            min_y: self.min_y - margin,
            max_x: self.max_x + margin,
            max_y: self.max_y + margin,
        }
    }

    /// Whether a point is inside or on the rectangle.
    pub fn contains(self, point: Point) -> bool {
        point.x >= self.min_x - EPSILON_MM
            && point.x <= self.max_x + EPSILON_MM
            && point.y >= self.min_y - EPSILON_MM
            && point.y <= self.max_y + EPSILON_MM
    }
}

/// Euclidean distance between two points.
pub fn distance(a: Point, b: Point) -> f32 {
    ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt()
}

/// Whether two points are within [`EPSILON_MM`] of each other.
pub fn points_approx_eq(a: Point, b: Point) -> bool {
    distance(a, b) <= EPSILON_MM
}

/// Total drawn length of one polyline, including its closing segment.
pub fn polyline_length(polyline: &Polyline) -> f32 {
    let mut length = 0.0;
    for pair in polyline.points.windows(2) {
        length += distance(pair[0], pair[1]);
    }
    if polyline.closed
        && let (Some(first), Some(last)) = (polyline.points.first(), polyline.points.last())
    {
        length += distance(*last, *first);
    }
    length
}

/// Signed area of a closed polyline. Positive is counter-clockwise in standard
/// Cartesian coordinates. Open paths return `None` because their closure would
/// be an invention rather than a boundary.
pub fn signed_area(polyline: &Polyline) -> Option<f32> {
    if !polyline.closed || polyline.points.len() < 3 {
        return None;
    }
    let mut area = 0.0;
    for index in 0..polyline.points.len() {
        let a = polyline.points[index];
        let b = polyline.points[(index + 1) % polyline.points.len()];
        area += a.x * b.y - b.x * a.y;
    }
    Some(area * 0.5)
}

/// Returns a unit vector in the direction from `a` to `b`, or `None` for a
/// degenerate segment.
pub fn unit_direction(a: Point, b: Point) -> Option<Point> {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let length = (dx * dx + dy * dy).sqrt();
    if length <= EPSILON_MM {
        None
    } else {
        Some(Point::new(dx / length, dy / length))
    }
}

/// Ray-casting point-in-polygon test. Points on an edge count as inside.
pub fn point_in_polygon(point: Point, polygon: &Polyline) -> bool {
    if !polygon.closed || polygon.points.len() < 3 {
        return false;
    }
    let mut inside = false;
    for index in 0..polygon.points.len() {
        let a = polygon.points[index];
        let b = polygon.points[(index + 1) % polygon.points.len()];
        if point_on_segment(point, a, b) {
            return true;
        }
        let crosses = (a.y > point.y) != (b.y > point.y);
        if crosses {
            let x = (b.x - a.x) * (point.y - a.y) / (b.y - a.y) + a.x;
            if point.x < x {
                inside = !inside;
            }
        }
    }
    inside
}

fn point_on_segment(point: Point, a: Point, b: Point) -> bool {
    let cross = (b.x - a.x) * (point.y - a.y) - (b.y - a.y) * (point.x - a.x);
    if cross.abs() > EPSILON_MM {
        return false;
    }
    point.x >= a.x.min(b.x) - EPSILON_MM
        && point.x <= a.x.max(b.x) + EPSILON_MM
        && point.y >= a.y.min(b.y) - EPSILON_MM
        && point.y <= a.y.max(b.y) + EPSILON_MM
}

/// Whether two line segments cross or touch. Adjacent segments should be
/// filtered by the caller when only true crossings matter.
pub fn segments_intersect(a: Point, b: Point, c: Point, d: Point) -> bool {
    let o1 = orientation(a, b, c);
    let o2 = orientation(a, b, d);
    let o3 = orientation(c, d, a);
    let o4 = orientation(c, d, b);
    let scale = distance(a, b).max(distance(c, d)).max(EPSILON_MM);
    let tolerance = ON_SEGMENT_MM * scale;

    if o1.abs() <= tolerance && point_on_segment(c, a, b) {
        return true;
    }
    if o2.abs() <= tolerance && point_on_segment(d, a, b) {
        return true;
    }
    if o3.abs() <= tolerance && point_on_segment(a, c, d) {
        return true;
    }
    if o4.abs() <= tolerance && point_on_segment(b, c, d) {
        return true;
    }

    (o1 > 0.0) != (o2 > 0.0) && (o3 > 0.0) != (o4 > 0.0)
}

/// Shortest distance between a point and a segment, in millimetres.
pub fn point_segment_distance(point: Point, a: Point, b: Point) -> f32 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let length_squared = dx * dx + dy * dy;
    if length_squared <= EPSILON_MM * EPSILON_MM {
        return distance(point, a);
    }
    let t = (((point.x - a.x) * dx + (point.y - a.y) * dy) / length_squared).clamp(0.0, 1.0);
    distance(point, Point::new(a.x + dx * t, a.y + dy * t))
}

/// Shortest distance between two segments, in millimetres. Crossing or
/// touching segments are zero apart.
pub fn segment_distance(a: Point, b: Point, c: Point, d: Point) -> f32 {
    if segments_intersect(a, b, c, d) {
        return 0.0;
    }
    point_segment_distance(a, c, d)
        .min(point_segment_distance(b, c, d))
        .min(point_segment_distance(c, a, b))
        .min(point_segment_distance(d, a, b))
}

fn orientation(a: Point, b: Point, c: Point) -> f32 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

/// Removes consecutive duplicate points. For a closed path, removes a final
/// point that duplicates the first so the encoder does not draw a zero-length
/// closing segment.
pub fn dedupe_points(polyline: &Polyline) -> Polyline {
    let mut points: Vec<Point> = Vec::with_capacity(polyline.points.len());
    for point in &polyline.points {
        if points
            .last()
            .is_none_or(|last| !points_approx_eq(*last, *point))
        {
            points.push(*point);
        }
    }
    if polyline.closed && points.len() > 1 && points_approx_eq(points[0], *points.last().unwrap()) {
        points.pop();
    }
    Polyline {
        points,
        closed: polyline.closed,
    }
}

/// Reverses the drawing direction of a polyline.
pub fn reversed(polyline: &Polyline) -> Polyline {
    let mut points = polyline.points.clone();
    points.reverse();
    Polyline {
        points,
        closed: polyline.closed,
    }
}

/// Rotates a closed path so it starts at the vertex nearest `target`. Open
/// paths are returned unchanged.
pub fn rotate_closed_to_nearest(polyline: &Polyline, target: Point) -> Polyline {
    if !polyline.closed || polyline.points.len() < 2 {
        return polyline.clone();
    }
    let Some((index, _)) = polyline.points.iter().enumerate().min_by(|(_, a), (_, b)| {
        distance(**a, target)
            .partial_cmp(&distance(**b, target))
            .unwrap_or(std::cmp::Ordering::Equal)
    }) else {
        return polyline.clone();
    };
    if index == 0 {
        return polyline.clone();
    }
    let mut points = Vec::with_capacity(polyline.points.len());
    points.extend_from_slice(&polyline.points[index..]);
    points.extend_from_slice(&polyline.points[..index]);
    Polyline {
        points,
        closed: true,
    }
}

/// Ramer-Douglas-Peucker simplification. A tolerance of zero returns a deduped
/// copy. Closed paths keep their closure.
pub fn simplify(polyline: &Polyline, tolerance_mm: f32) -> Polyline {
    let deduped = dedupe_points(polyline);
    if tolerance_mm <= EPSILON_MM || deduped.points.len() < 3 {
        return deduped;
    }
    let mut points = deduped.points.clone();
    if deduped.closed {
        points.push(points[0]);
    }
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;
    simplify_section(&points, 0, points.len() - 1, tolerance_mm, &mut keep);
    let mut simplified: Vec<Point> = points
        .iter()
        .zip(keep)
        .filter_map(|(point, keep)| keep.then_some(*point))
        .collect();
    if deduped.closed
        && simplified.len() > 1
        && points_approx_eq(simplified[0], *simplified.last().unwrap())
    {
        simplified.pop();
    }
    Polyline {
        points: simplified,
        closed: deduped.closed,
    }
}

fn simplify_section(
    points: &[Point],
    first: usize,
    last: usize,
    tolerance_mm: f32,
    keep: &mut [bool],
) {
    if last <= first + 1 {
        return;
    }
    let a = points[first];
    let b = points[last];
    let mut farthest = first;
    let mut farthest_distance = 0.0f32;
    for (index, point) in points.iter().enumerate().take(last).skip(first + 1) {
        let distance = point_line_distance(*point, a, b);
        if distance > farthest_distance {
            farthest_distance = distance;
            farthest = index;
        }
    }
    if farthest_distance > tolerance_mm {
        keep[farthest] = true;
        simplify_section(points, first, farthest, tolerance_mm, keep);
        simplify_section(points, farthest, last, tolerance_mm, keep);
    }
}

fn point_line_distance(point: Point, a: Point, b: Point) -> f32 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let length_squared = dx * dx + dy * dy;
    if length_squared <= EPSILON_MM * EPSILON_MM {
        return distance(point, a);
    }
    ((point.x - a.x) * dy - (point.y - a.y) * dx).abs() / length_squared.sqrt()
}

/// Whether two paths describe the same cut, ignoring direction and, for closed
/// paths, the starting vertex.
pub fn paths_equal(a: &Polyline, b: &Polyline) -> bool {
    if a.closed != b.closed || a.points.len() != b.points.len() {
        return false;
    }
    if a.points.len() < 2 {
        return false;
    }
    if points_sequence_equal(&a.points, &b.points) {
        return true;
    }
    let reversed = reversed(a);
    if points_sequence_equal(&reversed.points, &b.points) {
        return true;
    }
    if !a.closed {
        return false;
    }
    for offset in 1..a.points.len() {
        let rotated: Vec<Point> = (0..a.points.len())
            .map(|index| a.points[(index + offset) % a.points.len()])
            .collect();
        if points_sequence_equal(&rotated, &b.points) {
            return true;
        }
        let reversed: Vec<Point> = (0..a.points.len())
            .map(|index| a.points[(offset + a.points.len() - index) % a.points.len()])
            .collect();
        if points_sequence_equal(&reversed, &b.points) {
            return true;
        }
    }
    false
}

fn points_sequence_equal(a: &[Point], b: &[Point]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| points_approx_eq(*a, *b))
}

/// Whether two paths describe the same cut within `tolerance_mm`, ignoring
/// direction and, for closed paths, the starting vertex. This is the tolerance
/// form of [`paths_equal`] for near-duplicate imports, and it compares paths
/// with the same point count only.
pub fn paths_within(a: &Polyline, b: &Polyline, tolerance_mm: f32) -> bool {
    let tolerance = tolerance_mm.max(EPSILON_MM);
    if a.closed != b.closed || a.points.len() != b.points.len() || a.points.len() < 2 {
        return false;
    }
    if sequences_within(&a.points, &b.points, tolerance) {
        return true;
    }
    let reversed_points: Vec<Point> = a.points.iter().rev().copied().collect();
    if sequences_within(&reversed_points, &b.points, tolerance) {
        return true;
    }
    if !a.closed {
        return false;
    }
    let count = a.points.len();
    for offset in 1..count {
        let rotated: Vec<Point> = (0..count)
            .map(|index| a.points[(index + offset) % count])
            .collect();
        if sequences_within(&rotated, &b.points, tolerance) {
            return true;
        }
        let reversed: Vec<Point> = (0..count)
            .map(|index| a.points[(offset + count - index) % count])
            .collect();
        if sequences_within(&reversed, &b.points, tolerance) {
            return true;
        }
    }
    false
}

fn sequences_within(a: &[Point], b: &[Point], tolerance_mm: f32) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| distance(*a, *b) <= tolerance_mm)
}

/// Bounds of one segment, or `None` when an endpoint is not finite.
pub fn segment_bounds(a: Point, b: Point) -> Option<Bounds> {
    Bounds::from_points([a, b])
}

fn bucket_index(value: f32, cell_mm: f32) -> i32 {
    let index = (value / cell_mm).floor();
    if index.is_finite() {
        index.clamp(-1.0e9, 1.0e9) as i32
    } else {
        0
    }
}

/// A coarse bucket index over path bounds, used to compare only nearby paths
/// when looking for duplicates. A query checks the eight neighbouring buckets
/// as well, so two nearly equal paths land in comparable buckets even when
/// their corners straddle a bucket edge.
#[derive(Clone, Debug)]
pub struct BoundsGrid {
    cell_mm: f32,
    cells: HashMap<(i32, i32), Vec<usize>>,
}

impl Default for BoundsGrid {
    fn default() -> Self {
        Self::new(1.0)
    }
}

impl BoundsGrid {
    /// Creates an index with buckets of `cell_mm` millimetres.
    pub fn new(cell_mm: f32) -> Self {
        Self {
            cell_mm: cell_mm.max(EPSILON_MM),
            cells: HashMap::new(),
        }
    }

    /// Records `index` under the bucket holding its lower-left corner.
    pub fn insert(&mut self, index: usize, bounds: Bounds) {
        let key = self.key(bounds.min_x, bounds.min_y);
        self.cells.entry(key).or_default().push(index);
    }

    /// Returns sorted candidate indices whose buckets touch `bounds`.
    pub fn candidates(&self, bounds: Bounds) -> Vec<usize> {
        let base = self.key(bounds.min_x, bounds.min_y);
        let mut found = Vec::new();
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(indices) = self.cells.get(&(base.0 + dx, base.1 + dy)) {
                    found.extend_from_slice(indices);
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    fn key(&self, x: f32, y: f32) -> (i32, i32) {
        (bucket_index(x, self.cell_mm), bucket_index(y, self.cell_mm))
    }
}

/// A coarse bucket index over segment bounding boxes. It limits pairwise
/// intersection and clearance checks to segments that share a bucket, so a long
/// path is not compared against every other segment in the job.
#[derive(Clone, Debug)]
pub struct SegmentGrid {
    cell_mm: f32,
    cells: HashMap<(i32, i32), Vec<usize>>,
}

impl SegmentGrid {
    /// Creates a grid sized so a typical segment covers a few buckets.
    pub fn new(width_mm: f32, height_mm: f32, count: usize) -> Self {
        let span = width_mm.max(height_mm).max(1.0);
        let cell_mm = (span / (count.max(1) as f32).sqrt()).max(0.5);
        Self {
            cell_mm,
            cells: HashMap::new(),
        }
    }

    /// Records `index` under every bucket its bounding box touches.
    pub fn insert(&mut self, index: usize, a: Point, b: Point) {
        if let Some(bounds) = segment_bounds(a, b) {
            for key in self.keys(bounds) {
                self.cells.entry(key).or_default().push(index);
            }
        }
    }

    /// Returns sorted indices whose buckets overlap `bounds`. A caller that is
    /// looking for clearance must expand `bounds` by that clearance first.
    pub fn candidates(&self, bounds: Bounds) -> Vec<usize> {
        let mut found = Vec::new();
        for key in self.keys(bounds) {
            if let Some(indices) = self.cells.get(&key) {
                found.extend_from_slice(indices);
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    fn keys(&self, bounds: Bounds) -> Vec<(i32, i32)> {
        let min_x = bucket_index(bounds.min_x, self.cell_mm);
        let min_y = bucket_index(bounds.min_y, self.cell_mm);
        let max_x = bucket_index(bounds.max_x, self.cell_mm);
        let max_y = bucket_index(bounds.max_y, self.cell_mm);
        let span = (i64::from(max_x) - i64::from(min_x) + 1)
            .saturating_mul(i64::from(max_y) - i64::from(min_y) + 1);
        if span > 4096 {
            return vec![(min_x, min_y)];
        }
        let mut keys = Vec::new();
        for x in min_x..=max_x {
            for y in min_y..=max_y {
                keys.push((x, y));
            }
        }
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn bounds_and_length_include_the_closing_segment() {
        let square = square(10.0);
        let bounds = Bounds::from_polylines(std::slice::from_ref(&square)).unwrap();
        assert_eq!(bounds.width(), 10.0);
        assert_eq!(bounds.height(), 10.0);
        assert_eq!(polyline_length(&square), 40.0);
        assert_eq!(signed_area(&square), Some(100.0));
    }

    #[test]
    fn point_in_polygon_handles_inside_outside_and_edge() {
        let square = square(10.0);
        assert!(point_in_polygon(Point::new(5.0, 5.0), &square));
        assert!(!point_in_polygon(Point::new(15.0, 5.0), &square));
        assert!(point_in_polygon(Point::new(0.0, 5.0), &square));
    }

    #[test]
    fn duplicate_paths_match_regardless_of_start_and_direction() {
        let a = square(10.0);
        let mut b = square(10.0);
        b.points.rotate_left(2);
        assert!(paths_equal(&a, &b));
        assert!(paths_equal(&a, &reversed(&b)));
    }

    #[test]
    fn simplification_keeps_a_rectangle_corner() {
        let simplified = simplify(&square(10.0), 0.5);
        assert_eq!(simplified.points.len(), 4);
        assert!(simplified.closed);
    }

    #[test]
    fn rotation_starts_at_the_nearest_vertex() {
        let square = square(10.0);
        let rotated = rotate_closed_to_nearest(&square, Point::new(11.0, 11.0));
        assert_eq!(rotated.points[0], Point::new(10.0, 10.0));
    }

    #[test]
    fn near_duplicate_paths_match_within_a_tolerance() {
        let a = square(10.0);
        let mut b = square(10.0);
        for point in &mut b.points {
            point.x += 0.02;
        }
        assert!(!paths_equal(&a, &b));
        assert!(paths_within(&a, &b, 0.05));
        assert!(!paths_within(&a, &b, 0.01));
    }

    #[test]
    fn segment_distance_reports_gaps_and_contacts() {
        let a = Point::new(0.0, 0.0);
        let b = Point::new(10.0, 0.0);
        assert_eq!(
            segment_distance(a, b, Point::new(0.0, 2.0), Point::new(10.0, 2.0)),
            2.0
        );
        assert_eq!(
            segment_distance(a, b, Point::new(5.0, -1.0), Point::new(5.0, 1.0)),
            0.0
        );
    }

    #[test]
    fn bounds_grid_returns_only_nearby_paths() {
        let mut grid = BoundsGrid::new(1.0);
        grid.insert(
            0,
            Bounds {
                min_x: 0.0,
                min_y: 0.0,
                max_x: 10.0,
                max_y: 10.0,
            },
        );
        grid.insert(
            1,
            Bounds {
                min_x: 200.0,
                min_y: 200.0,
                max_x: 210.0,
                max_y: 210.0,
            },
        );
        let nearby = grid.candidates(Bounds {
            min_x: 0.02,
            min_y: 0.0,
            max_x: 10.02,
            max_y: 10.0,
        });
        assert_eq!(nearby, vec![0]);
    }

    #[test]
    fn segment_grid_returns_only_overlapping_segments() {
        let mut grid = SegmentGrid::new(10.0, 10.0, 4);
        grid.insert(0, Point::new(0.0, 0.0), Point::new(10.0, 0.0));
        grid.insert(1, Point::new(0.0, 5.0), Point::new(10.0, 5.0));
        let bounds = Bounds {
            min_x: 4.0,
            min_y: -1.0,
            max_x: 6.0,
            max_y: 6.0,
        };
        let candidates = grid.candidates(bounds);
        assert!(candidates.contains(&0));
        assert!(candidates.contains(&1));
    }
}
