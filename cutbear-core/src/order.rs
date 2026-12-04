//! Cut-order optimization.

use editor_plotter::{Point, Polyline};
use serde::{Deserialize, Serialize};

use crate::geometry::{distance, point_in_polygon, rotate_closed_to_nearest, signed_area};

/// How paths are ordered before sending.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CutOrder {
    /// Keep the order produced by the document and layer stack.
    #[default]
    AsIs,
    /// Cut contained details and small parts before their outer borders, then
    /// start each path at the vertex nearest the previous path's end.
    InsideOut,
}

impl CutOrder {
    /// Short label for the UI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::AsIs => "Document order",
            Self::InsideOut => "Inside out, shortest travel",
        }
    }
}

/// Ordering result.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OrderReport {
    /// Tool-up travel between path starts, in millimetres.
    pub travel_mm: f32,
    /// Whether the path vector was reordered.
    pub reordered: bool,
}

/// Reorders paths and rotates or reverses each one to reduce travel.
pub fn optimize(polylines: &mut Vec<Polyline>, order: CutOrder, start: Point) -> OrderReport {
    if order == CutOrder::AsIs {
        return OrderReport::default();
    }
    if polylines.len() < 2 {
        return OrderReport::default();
    }

    let mut decorated: Vec<(usize, usize, f32, Polyline)> = polylines
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let area = signed_area(path).map_or(0.0, f32::abs);
            let depth = containment_depth(index, path, polylines);
            (index, depth, area, path.clone())
        })
        .collect();
    decorated.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.2.total_cmp(&b.2))
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut cursor = start;
    let mut travel_mm = 0.0;
    for (_, _, _, path) in &mut decorated {
        if path.points.is_empty() {
            continue;
        }
        let optimized = if path.closed {
            rotate_closed_to_nearest(path, cursor)
        } else {
            let first = path.points[0];
            let last = *path.points.last().expect("path has points");
            if distance(cursor, last) < distance(cursor, first) {
                let mut reversed = path.clone();
                reversed.points.reverse();
                reversed
            } else {
                path.clone()
            }
        };
        let first = optimized.points[0];
        travel_mm += distance(cursor, first);
        cursor = *optimized.points.last().expect("path has points");
        *path = optimized;
    }

    *polylines = decorated.into_iter().map(|(_, _, _, path)| path).collect();
    OrderReport {
        travel_mm,
        reordered: true,
    }
}

fn containment_depth(index: usize, path: &Polyline, all: &[Polyline]) -> usize {
    if !path.closed || path.points.len() < 3 {
        return 0;
    }
    let point = path.points[0];
    all.iter()
        .enumerate()
        .filter(|(other_index, _)| *other_index != index)
        .map(|(_, other)| other)
        .filter(|other| other.closed && other.points.len() >= 3)
        .filter(|other| point_in_polygon(point, other))
        .count()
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
    fn inside_out_puts_the_small_contained_path_first() {
        let mut paths = vec![square(0.0, 0.0, 100.0), square(40.0, 40.0, 10.0)];
        let report = optimize(&mut paths, CutOrder::InsideOut, Point::new(0.0, 0.0));
        assert!(report.reordered);
        assert_eq!(paths[0].points[0], Point::new(40.0, 40.0));
    }

    #[test]
    fn as_is_does_not_reorder() {
        let mut paths = vec![square(0.0, 0.0, 100.0), square(40.0, 40.0, 10.0)];
        let before = paths.clone();
        let report = optimize(&mut paths, CutOrder::AsIs, Point::new(0.0, 0.0));
        assert_eq!(paths, before);
        assert!(!report.reordered);
    }

    #[test]
    fn rotation_chooses_the_nearest_start_vertex() {
        let mut paths = vec![square(0.0, 0.0, 10.0), square(100.0, 0.0, 10.0)];
        optimize(&mut paths, CutOrder::InsideOut, Point::new(99.0, 0.0));
        assert_eq!(paths[1].points[0], Point::new(100.0, 0.0));
    }
}
