//! Adaptive flattening of editable vector paths into cuttable polylines.

use editor_core::{Affine2D, AnchorPoint, VectorPath};

pub use cutbear_core::{Point, Polyline};

const MAX_DEPTH: u8 = 16;

/// Flattens every subpath in `path` into polylines.
///
/// `transform` maps the path into cutter coordinates. When it maps document
/// pixels to millimetres, `tolerance` is the maximum flattening error in
/// millimetres. Degenerate subpaths with fewer than two anchors are skipped.
pub fn flatten_path(path: &VectorPath, transform: Affine2D, tolerance: f32) -> Vec<Polyline> {
    let tolerance = if tolerance.is_finite() {
        tolerance.max(0.001)
    } else {
        0.001
    };
    let mut out = Vec::new();

    for subpath in &path.subpaths {
        if subpath.points.len() < 2 {
            continue;
        }

        let first = transform.transform_point(subpath.points[0].pos);
        let mut points = vec![Point::new(first[0], first[1])];
        let segment_count = if subpath.closed {
            subpath.points.len()
        } else {
            subpath.points.len() - 1
        };

        for index in 0..segment_count {
            let a = subpath.points[index];
            let b = subpath.points[(index + 1) % subpath.points.len()];
            flatten_segment(a, b, transform, tolerance, &mut points);
        }

        if subpath.closed
            && points.len() > 1
            && points[0].approx_eq(*points.last().expect("polyline is not empty"))
        {
            points.pop();
        }

        if points.len() >= 2 {
            out.push(Polyline {
                points,
                closed: subpath.closed,
            });
        }
    }

    out
}

fn flatten_segment(
    a: AnchorPoint,
    b: AnchorPoint,
    transform: Affine2D,
    tolerance: f32,
    out: &mut Vec<Point>,
) {
    let p0 = to_point(transform.transform_point(a.pos));
    let p1 = to_point(transform.transform_point(a.handle_out));
    let p2 = to_point(transform.transform_point(b.handle_in));
    let p3 = to_point(transform.transform_point(b.pos));

    if p1.approx_eq(p0) && p2.approx_eq(p3) {
        push_unique(out, p3);
        return;
    }

    flatten_cubic(p0, p1, p2, p3, tolerance, out, 0);
}

fn flatten_cubic(
    p0: Point,
    p1: Point,
    p2: Point,
    p3: Point,
    tolerance: f32,
    out: &mut Vec<Point>,
    depth: u8,
) {
    if depth >= MAX_DEPTH || flat_enough(p0, p1, p2, p3, tolerance) {
        push_unique(out, p3);
        return;
    }

    let p01 = midpoint(p0, p1);
    let p12 = midpoint(p1, p2);
    let p23 = midpoint(p2, p3);
    let p012 = midpoint(p01, p12);
    let p123 = midpoint(p12, p23);
    let p0123 = midpoint(p012, p123);

    flatten_cubic(p0, p01, p012, p0123, tolerance, out, depth + 1);
    flatten_cubic(p0123, p123, p23, p3, tolerance, out, depth + 1);
}

fn flat_enough(p0: Point, p1: Point, p2: Point, p3: Point, tolerance: f32) -> bool {
    point_line_distance(p1, p0, p3) <= tolerance && point_line_distance(p2, p0, p3) <= tolerance
}

fn point_line_distance(point: Point, start: Point, end: Point) -> f32 {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let length_squared = dx * dx + dy * dy;
    if length_squared <= f32::EPSILON {
        return ((point.x - start.x).powi(2) + (point.y - start.y).powi(2)).sqrt();
    }

    ((point.x - start.x) * dy - (point.y - start.y) * dx).abs() / length_squared.sqrt()
}

fn midpoint(a: Point, b: Point) -> Point {
    Point::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5)
}

fn to_point(value: [f32; 2]) -> Point {
    Point::new(value[0], value[1])
}

fn push_unique(points: &mut Vec<Point>, point: Point) {
    if points.last().is_none_or(|last| !last.approx_eq(point)) {
        points.push(point);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor_core::{AnchorPoint, VectorPath, VectorSubpath};

    #[test]
    fn straight_rectangle_keeps_its_corners() {
        let path = VectorPath::rectangle(10.0, 10.0, 10.0, 10.0, 0.0);
        let polylines = flatten_path(&path, Affine2D::IDENTITY, 0.05);

        assert_eq!(polylines.len(), 1);
        assert!(polylines[0].closed);
        assert_eq!(polylines[0].points.len(), 4);
        assert_eq!(polylines[0].points[0], Point::new(10.0, 10.0));
        assert_eq!(polylines[0].points[1], Point::new(20.0, 10.0));
        assert_eq!(polylines[0].points[2], Point::new(20.0, 20.0));
        assert_eq!(polylines[0].points[3], Point::new(10.0, 20.0));
    }

    #[test]
    fn curved_path_gets_more_points_at_a_tighter_tolerance() {
        let path = VectorPath {
            subpaths: vec![VectorSubpath {
                points: vec![
                    AnchorPoint::smooth([0.0, 0.0], [0.0, 0.0], [0.0, 40.0]),
                    AnchorPoint::smooth([100.0, 0.0], [100.0, 40.0], [100.0, 0.0]),
                ],
                closed: false,
            }],
        };

        let coarse = flatten_path(&path, Affine2D::IDENTITY, 10.0);
        let fine = flatten_path(&path, Affine2D::IDENTITY, 0.1);

        assert_eq!(coarse.len(), 1);
        assert_eq!(fine.len(), 1);
        assert!(fine[0].points.len() > coarse[0].points.len());
        assert_eq!(fine[0].points[0], Point::new(0.0, 0.0));
        assert_eq!(
            *fine[0].points.last().expect("flattened curve is not empty"),
            Point::new(100.0, 0.0)
        );
    }

    #[test]
    fn transform_is_applied_before_flattening() {
        let path = VectorPath::rectangle(0.0, 0.0, 10.0, 5.0, 0.0);
        let transform = Affine2D::scale(2.0, 3.0);
        let polylines = flatten_path(&path, transform, 0.05);

        assert_eq!(polylines[0].points[1], Point::new(20.0, 0.0));
        assert_eq!(polylines[0].points[2], Point::new(20.0, 15.0));
    }
}
