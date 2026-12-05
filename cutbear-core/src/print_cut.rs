//! Manual print-and-cut alignment.
//!
//! CutBear never prints. The operator prints the artwork with the
//! registration crosses from [`registration_marks`], loads that sheet in the
//! cutter, jogs the blade to two crosses, and types those positions. The
//! correction then rotates, scales, and shifts the job so the cut follows
//! the print instead of drifting with the sheet.
//!
//! A two-point correction cannot remove paper stretch, so the marks are
//! placed as far apart as the artwork allows and the correction is limited
//! to a plausible misalignment.

use crate::geometry::{Bounds, distance};
use crate::model::{Point, Polyline};

/// Default cross arm, in millimetres, before scaling to the mark size.
pub const DEFAULT_MARK_MM: f32 = 3.0;
/// Default distance from the artwork corner to a mark centre, in millimetres.
pub const DEFAULT_MARK_INSET_MM: f32 = 5.0;
/// Largest accepted difference between the printed and artwork lengths, as a
/// fraction of the artwork length.
pub const MAX_MARK_SCALE: f32 = 0.25;
/// Shortest accepted distance between the two measured marks, in millimetres.
pub const MIN_MARK_SPACING_MM: f32 = 10.0;

/// Registration crosses at the four corners of the printed artwork.
///
/// The half-arm is `size_mm`, and each centre sits `inset_mm` inside the
/// artwork corner. Both are clamped so the crosses stay inside a small
/// artwork instead of crossing its edges.
pub fn registration_marks(bounds: Bounds, size_mm: f32, inset_mm: f32) -> Vec<Polyline> {
    let width = (bounds.max_x - bounds.min_x).max(1.0);
    let height = (bounds.max_y - bounds.min_y).max(1.0);
    let inset = inset_mm.clamp(0.0, 0.25 * width.min(height));
    let arm = size_mm.clamp(0.2, inset.max(0.2));
    let mut marks = Vec::with_capacity(8);
    for (x, y) in [
        (bounds.min_x + inset, bounds.min_y + inset),
        (bounds.max_x - inset, bounds.min_y + inset),
        (bounds.min_x + inset, bounds.max_y - inset),
        (bounds.max_x - inset, bounds.max_y - inset),
    ] {
        marks.push(Polyline {
            points: vec![Point::new(x - arm, y), Point::new(x + arm, y)],
            closed: false,
        });
        marks.push(Polyline {
            points: vec![Point::new(x, y - arm), Point::new(x, y + arm)],
            closed: false,
        });
    }
    marks
}

/// The printed sheet's rotation, scale, and origin relative to the artwork.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrintCutCorrection {
    /// Rotation of the printed sheet, in radians, clockwise in document space.
    pub rotation: f32,
    /// Printed length as a fraction of the artwork length.
    pub scale: f32,
    /// First mark centre in artwork millimetres.
    pub artwork_origin: Point,
    /// First mark centre measured on the loaded sheet, in millimetres.
    pub machine_origin: Point,
}

impl PrintCutCorrection {
    /// A correction that leaves the job exactly where it was placed.
    pub fn identity() -> Self {
        Self {
            rotation: 0.0,
            scale: 1.0,
            artwork_origin: Point::new(0.0, 0.0),
            machine_origin: Point::new(0.0, 0.0),
        }
    }

    /// Whether the correction would move the job.
    pub fn is_identity(&self) -> bool {
        self.rotation.abs() < 1.0e-5 && (self.scale - 1.0).abs() < 1.0e-5
    }

    /// Solves the correction from two marks: where they are in the artwork
    /// and where the operator found them on the loaded sheet.
    ///
    /// The first mark is the pivot, so the rotation and scale turn around
    /// it. Both lengths must be at least [`MIN_MARK_SPACING_MM`], and a
    /// scale further than [`MAX_MARK_SCALE`] from 1 is refused as a
    /// measurement mistake rather than used to distort the cut.
    pub fn from_marks(
        artwork_a: Point,
        artwork_b: Point,
        machine_a: Point,
        machine_b: Point,
    ) -> Result<Self, PrintCutError> {
        for point in [artwork_a, artwork_b, machine_a, machine_b] {
            if !point.x.is_finite() || !point.y.is_finite() {
                return Err(PrintCutError::NotFinite);
            }
        }
        let artwork_length = distance(artwork_a, artwork_b);
        let machine_length = distance(machine_a, machine_b);
        if artwork_length < MIN_MARK_SPACING_MM || machine_length < MIN_MARK_SPACING_MM {
            return Err(PrintCutError::MarksTooClose {
                spacing_mm: artwork_length.min(machine_length),
            });
        }
        let scale = machine_length / artwork_length;
        if (scale - 1.0).abs() > MAX_MARK_SCALE {
            return Err(PrintCutError::ScaleOutOfRange { scale });
        }
        let rotation = angle(machine_a, machine_b) - angle(artwork_a, artwork_b);
        Ok(Self {
            rotation: wrap_angle(rotation),
            scale,
            artwork_origin: artwork_a,
            machine_origin: machine_a,
        })
    }

    /// Moves the job onto the printed sheet in place.
    pub fn apply(&self, polylines: &mut [Polyline]) {
        if self.is_identity() && self.machine_origin.approx_eq(self.artwork_origin) {
            return;
        }
        let (sin, cos) = self.rotation.sin_cos();
        for polyline in polylines.iter_mut() {
            for point in &mut polyline.points {
                let dx = (point.x - self.artwork_origin.x) * self.scale;
                let dy = (point.y - self.artwork_origin.y) * self.scale;
                point.x = self.machine_origin.x + dx * cos - dy * sin;
                point.y = self.machine_origin.y + dx * sin + dy * cos;
            }
        }
    }

    /// One line for the panel, in the operator's terms.
    pub fn describe(&self) -> String {
        format!(
            "Rotated {:.2}°, scaled {:.2}%, first mark at {:.1}, {:.1} mm",
            self.rotation.to_degrees(),
            self.scale * 100.0,
            self.machine_origin.x,
            self.machine_origin.y
        )
    }
}

fn angle(a: Point, b: Point) -> f32 {
    (b.y - a.y).atan2(b.x - a.x)
}

fn wrap_angle(angle: f32) -> f32 {
    let two_pi = std::f32::consts::TAU;
    let wrapped = (angle + std::f32::consts::PI).rem_euclid(two_pi) - std::f32::consts::PI;
    if wrapped.is_finite() { wrapped } else { 0.0 }
}

/// Why a two-mark correction could not be solved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PrintCutError {
    /// A mark position was not a finite number.
    NotFinite,
    /// The two marks are too close together to set a direction.
    MarksTooClose {
        /// The shorter of the two mark distances, in millimetres.
        spacing_mm: f32,
    },
    /// The measured length differs from the artwork by more than is plausible.
    ScaleOutOfRange {
        /// Measured length as a fraction of the artwork length.
        scale: f32,
    },
}

impl std::fmt::Display for PrintCutError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFinite => write!(out, "Enter both mark positions as numbers"),
            Self::MarksTooClose { spacing_mm } => write!(
                out,
                "The marks are {spacing_mm:.1} mm apart; they need at least {MIN_MARK_SPACING_MM:.0} mm"
            ),
            Self::ScaleOutOfRange { scale } => write!(
                out,
                "The printed marks are {:.1}% of the artwork; check the measurement",
                scale * 100.0
            ),
        }
    }
}

impl std::error::Error for PrintCutError {}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f32 = 1.0e-3;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < EPS
    }

    #[test]
    fn four_crosses_sit_inside_the_artwork_corners() {
        let bounds = Bounds {
            min_x: 0.0,
            min_y: 0.0,
            max_x: 200.0,
            max_y: 300.0,
        };

        let marks = registration_marks(bounds, 3.0, 5.0);

        assert_eq!(marks.len(), 8);
        assert!(
            marks
                .iter()
                .all(|mark| !mark.closed && mark.points.len() == 2)
        );
        assert!(close(marks[0].points[0].x, 2.0));
        assert!(close(marks[0].points[1].x, 8.0));
        assert!(close(marks[0].points[0].y, 5.0));
    }

    #[test]
    fn small_artwork_keeps_its_crosses_inside() {
        let bounds = Bounds {
            min_x: 0.0,
            min_y: 0.0,
            max_x: 12.0,
            max_y: 12.0,
        };

        let marks = registration_marks(bounds, 20.0, 40.0);

        for mark in &marks {
            for point in &mark.points {
                assert!((0.0..=12.0).contains(&point.x), "x {}", point.x);
                assert!((0.0..=12.0).contains(&point.y), "y {}", point.y);
            }
        }
    }

    #[test]
    fn matching_marks_leave_the_job_in_place() {
        let a = Point::new(10.0, 20.0);
        let b = Point::new(110.0, 20.0);

        let correction = PrintCutCorrection::from_marks(a, b, a, b).expect("marks match");

        assert!(correction.is_identity());
        assert!(close(correction.scale, 1.0));
        assert!(close(correction.rotation, 0.0));
    }

    #[test]
    fn a_shifted_print_moves_the_whole_job() {
        let correction = PrintCutCorrection::from_marks(
            Point::new(0.0, 0.0),
            Point::new(100.0, 0.0),
            Point::new(5.0, -3.0),
            Point::new(105.0, -3.0),
        )
        .expect("the marks are consistent");

        let mut job = vec![Polyline {
            points: vec![Point::new(0.0, 0.0), Point::new(100.0, 50.0)],
            closed: false,
        }];
        correction.apply(&mut job);

        assert!(close(job[0].points[0].x, 5.0));
        assert!(close(job[0].points[0].y, -3.0));
        assert!(close(job[0].points[1].x, 105.0));
        assert!(close(job[0].points[1].y, 47.0));
    }

    #[test]
    fn a_skewed_sheet_is_rotated_and_scaled() {
        // The sheet came out 2% long and turned by a quarter turn.
        let correction = PrintCutCorrection::from_marks(
            Point::new(0.0, 0.0),
            Point::new(100.0, 0.0),
            Point::new(0.0, 0.0),
            Point::new(0.0, 102.0),
        )
        .expect("the marks are consistent");

        assert!(close(correction.rotation, std::f32::consts::FRAC_PI_2));
        assert!(close(correction.scale, 1.02));

        let mut job = vec![Polyline {
            points: vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)],
            closed: false,
        }];
        correction.apply(&mut job);

        assert!(close(job[0].points[1].x, 0.0));
        assert!(close(job[0].points[1].y, 10.2));
    }

    #[test]
    fn unusable_measurements_are_refused() {
        assert_eq!(
            PrintCutCorrection::from_marks(
                Point::new(0.0, 0.0),
                Point::new(5.0, 0.0),
                Point::new(0.0, 0.0),
                Point::new(5.0, 0.0),
            ),
            Err(PrintCutError::MarksTooClose { spacing_mm: 5.0 })
        );
        assert!(matches!(
            PrintCutCorrection::from_marks(
                Point::new(0.0, 0.0),
                Point::new(100.0, 0.0),
                Point::new(0.0, 0.0),
                Point::new(160.0, 0.0),
            ),
            Err(PrintCutError::ScaleOutOfRange { .. })
        ));
        assert_eq!(
            PrintCutCorrection::from_marks(
                Point::new(f32::NAN, 0.0),
                Point::new(100.0, 0.0),
                Point::new(0.0, 0.0),
                Point::new(100.0, 0.0),
            ),
            Err(PrintCutError::NotFinite)
        );
    }

    #[test]
    fn the_description_reports_rotation_and_scale() {
        let correction = PrintCutCorrection::from_marks(
            Point::new(0.0, 0.0),
            Point::new(100.0, 0.0),
            Point::new(1.0, 2.0),
            Point::new(101.0, 2.0),
        )
        .expect("the marks are consistent");

        let description = correction.describe();

        assert!(description.contains("0.00°"));
        assert!(description.contains("100.00%"));
        assert!(description.contains("1.0, 2.0 mm"));
    }
}
