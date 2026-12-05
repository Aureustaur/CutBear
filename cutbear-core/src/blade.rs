//! Blade-physics compensation for drag-knife cutters.

use crate::model::{Point, Polyline};
use serde::{Deserialize, Serialize};

use crate::geometry::{
    EPSILON_MM, dedupe_points, distance, points_approx_eq, signed_area, unit_direction,
};

/// Blade offset and overcut values for one job.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BladeSettings {
    /// Distance from the blade pivot to the cutting tip, in millimetres. The
    /// path is offset by this amount so corners stay sharp.
    pub offset_mm: f32,
    /// Distance the blade continues past a closed path's start point, in
    /// millimetres.
    pub overcut_mm: f32,
    /// Maximum miter extension, as a multiple of the blade offset.
    pub miter_limit: f32,
}

impl Default for BladeSettings {
    fn default() -> Self {
        Self {
            offset_mm: 0.0,
            overcut_mm: 0.0,
            miter_limit: 4.0,
        }
    }
}

impl BladeSettings {
    /// Clamps values the geometry engine can represent safely.
    pub fn sanitize(&mut self) {
        self.offset_mm = finite_or(self.offset_mm, 0.0).clamp(0.0, 2.0);
        self.overcut_mm = finite_or(self.overcut_mm, 0.0).clamp(0.0, 5.0);
        self.miter_limit = finite_or(self.miter_limit, 4.0).clamp(1.0, 20.0);
    }
}

fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// Applies blade offset and overcut to a set of cutter polylines.
///
/// Closed paths are offset by the blade pivot radius and then extended past
/// their start point. Open paths are extended at both ends when overcut is
/// enabled; offsetting an open path would produce two unrelated sides, so open
/// paths are left at their original position and a warning is returned.
pub fn compensate(polylines: &[Polyline], settings: BladeSettings) -> (Vec<Polyline>, Vec<String>) {
    let mut settings = settings;
    settings.sanitize();
    if settings.offset_mm <= EPSILON_MM && settings.overcut_mm <= EPSILON_MM {
        return (polylines.to_vec(), Vec::new());
    }

    let mut out = Vec::with_capacity(polylines.len());
    let mut warnings = Vec::new();
    for (index, polyline) in polylines.iter().enumerate() {
        let mut path = dedupe_points(polyline);
        if settings.offset_mm > EPSILON_MM {
            if path.closed {
                match offset_closed(&path, settings.offset_mm, settings.miter_limit) {
                    Some(offset) => path = offset,
                    None => warnings.push(format!(
                        "Path {} could not be offset; it was left at its original position",
                        index + 1
                    )),
                }
            } else {
                warnings.push(format!(
                    "Path {} is open, so blade offset was not applied to it",
                    index + 1
                ));
            }
        }
        if settings.overcut_mm > EPSILON_MM {
            path = add_overcut(&path, settings.overcut_mm);
        }
        if path.points.len() >= 2 {
            out.push(path);
        }
    }
    (out, warnings)
}

/// Offsets one closed contour by `distance_mm` and keeps sharp corners.
///
/// The winding decides which side is outward, so a positive distance always
/// grows the contour and a negative distance always shrinks it. Sharp corners
/// are mitered until they reach `miter_limit` times the distance, then the
/// averaged normal is used instead so the corner cannot spike.
pub(crate) fn offset_closed(
    polyline: &Polyline,
    distance_mm: f32,
    miter_limit: f32,
) -> Option<Polyline> {
    let points = &polyline.points;
    if points.len() < 3 {
        return None;
    }
    let area = signed_area(polyline)?;
    if area.abs() <= EPSILON_MM * EPSILON_MM {
        return None;
    }
    let outward_sign = if area > 0.0 { 1.0 } else { -1.0 };

    let mut offset_points = Vec::with_capacity(points.len());
    for index in 0..points.len() {
        let previous = points[(index + points.len() - 1) % points.len()];
        let current = points[index];
        let next = points[(index + 1) % points.len()];
        let Some(previous_direction) = unit_direction(previous, current) else {
            continue;
        };
        let Some(next_direction) = unit_direction(current, next) else {
            continue;
        };

        let previous_normal = right_normal(previous_direction, outward_sign);
        let next_normal = right_normal(next_direction, outward_sign);
        let previous_anchor = Point::new(
            previous.x + previous_normal.x * distance_mm,
            previous.y + previous_normal.y * distance_mm,
        );
        let next_anchor = Point::new(
            current.x + next_normal.x * distance_mm,
            current.y + next_normal.y * distance_mm,
        );

        let cross = cross_product(previous_direction, next_direction);
        let candidate = if cross.abs() > 1.0e-5 {
            let delta = Point::new(
                next_anchor.x - previous_anchor.x,
                next_anchor.y - previous_anchor.y,
            );
            let t = cross_product(delta, next_direction) / cross;
            Point::new(
                previous_anchor.x + previous_direction.x * t,
                previous_anchor.y + previous_direction.y * t,
            )
        } else {
            Point::new(
                current.x + (previous_normal.x + next_normal.x) * distance_mm * 0.5,
                current.y + (previous_normal.y + next_normal.y) * distance_mm * 0.5,
            )
        };

        let miter = distance(current, candidate);
        let limit = distance_mm.abs() * miter_limit;
        let point = if !candidate.x.is_finite() || !candidate.y.is_finite() || miter > limit {
            let mut normal = Point::new(
                previous_normal.x + next_normal.x,
                previous_normal.y + next_normal.y,
            );
            let normal_length = (normal.x * normal.x + normal.y * normal.y).sqrt();
            if normal_length <= EPSILON_MM {
                normal = previous_normal;
            } else {
                normal.x /= normal_length;
                normal.y /= normal_length;
            }
            Point::new(
                current.x + normal.x * distance_mm,
                current.y + normal.y * distance_mm,
            )
        } else {
            candidate
        };
        offset_points.push(point);
    }
    if offset_points.len() < 3 {
        return None;
    }
    Some(Polyline {
        points: offset_points,
        closed: true,
    })
}

fn right_normal(direction: Point, outward_sign: f32) -> Point {
    Point::new(direction.y * outward_sign, -direction.x * outward_sign)
}

fn cross_product(a: Point, b: Point) -> f32 {
    a.x * b.y - a.y * b.x
}

fn add_overcut(polyline: &Polyline, overcut_mm: f32) -> Polyline {
    let points = &polyline.points;
    if points.len() < 2 {
        return polyline.clone();
    }
    if polyline.closed {
        let first = points[0];
        let last = *points.last().expect("path has at least two points");
        let Some(direction) = unit_direction(last, first) else {
            return polyline.clone();
        };
        let mut out = points.clone();
        if !points_approx_eq(last, first) {
            out.push(first);
        }
        out.push(Point::new(
            first.x + direction.x * overcut_mm,
            first.y + direction.y * overcut_mm,
        ));
        Polyline {
            points: out,
            closed: false,
        }
    } else {
        let mut out = points.clone();
        if let Some(direction) = unit_direction(points[1], points[0]) {
            out.insert(
                0,
                Point::new(
                    points[0].x + direction.x * overcut_mm,
                    points[0].y + direction.y * overcut_mm,
                ),
            );
        }
        let last = *points.last().expect("path has at least two points");
        let previous = points[points.len() - 2];
        if let Some(direction) = unit_direction(previous, last) {
            out.push(Point::new(
                last.x + direction.x * overcut_mm,
                last.y + direction.y * overcut_mm,
            ));
        }
        Polyline {
            points: out,
            closed: false,
        }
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
    fn zero_settings_leave_geometry_unchanged() {
        let paths = vec![square(10.0)];
        let (out, warnings) = compensate(&paths, BladeSettings::default());
        assert_eq!(out, paths);
        assert!(warnings.is_empty());
    }

    #[test]
    fn offset_expands_a_counter_clockwise_square() {
        let settings = BladeSettings {
            offset_mm: 0.5,
            ..BladeSettings::default()
        };
        let (out, warnings) = compensate(&[square(10.0)], settings);
        assert!(warnings.is_empty());
        assert_eq!(
            out[0].points,
            vec![
                Point::new(-0.5, -0.5),
                Point::new(10.5, -0.5),
                Point::new(10.5, 10.5),
                Point::new(-0.5, 10.5),
            ]
        );
    }

    #[test]
    fn overcut_extends_past_the_start_and_opens_the_path() {
        let settings = BladeSettings {
            overcut_mm: 1.0,
            ..BladeSettings::default()
        };
        let (out, _) = compensate(&[square(10.0)], settings);
        assert!(!out[0].closed);
        assert_eq!(out[0].points[0], Point::new(0.0, 0.0));
        assert_eq!(out[0].points[4], Point::new(0.0, 0.0));
        assert_eq!(out[0].points[5], Point::new(0.0, -1.0));
    }

    #[test]
    fn open_paths_are_only_extended_at_the_ends() {
        let settings = BladeSettings {
            offset_mm: 0.5,
            overcut_mm: 1.0,
            ..BladeSettings::default()
        };
        let path = Polyline {
            points: vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)],
            closed: false,
        };
        let (out, warnings) = compensate(&[path], settings);
        assert_eq!(warnings.len(), 1);
        assert_eq!(
            out[0].points,
            vec![
                Point::new(-1.0, 0.0),
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(11.0, 0.0),
            ]
        );
    }
}
