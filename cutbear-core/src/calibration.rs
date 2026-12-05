//! Cutter calibration geometry and per-machine scale and origin correction.
//!
//! The offline half of calibration lives here: the test pattern that is cut
//! once, and the correction that is stored with a machine profile afterwards.
//! There is no hardware dependency in this module, so the correction math and
//! the pattern are testable without a cutter. Physical verification still
//! needs a cutter, a loaded sheet, and an operator with a ruler.

use serde::{Deserialize, Serialize};

use crate::geometry::EPSILON_MM;
use crate::model::{CutJob, Point, Polyline};
use crate::profile::CutterProfile;

/// Smallest scale correction a profile may store.
const MIN_SCALE: f32 = 0.90;
/// Largest scale correction a profile may store.
const MAX_SCALE: f32 = 1.10;
/// Largest origin correction a profile may store, in millimetres.
const MAX_ORIGIN_MM: f32 = 5.0;
/// Scale deviation treated as no correction at all.
const IDENTITY_EPSILON: f32 = 1.0e-6;
/// Scale deviation treated as within tolerance, as a fraction of nominal.
const SCALE_TOLERANCE: f32 = 0.005;
/// Origin correction above which the operator is warned, in millimetres.
const ORIGIN_WARNING_MM: f32 = 2.0;
/// Largest calibration pattern page, in millimetres.
const MAX_PAGE_MM: f32 = 400.0;
/// Distance between ruler ticks on the calibration pattern, in millimetres.
const RULER_STEP_MM: f32 = 10.0;
/// Ticks per long ruler mark on the calibration pattern.
const RULER_LONG_EVERY: i32 = 5;
/// Divisions in the calibration scale bar.
const SCALE_BAR_DIVISIONS: i32 = 20;

/// A per-machine correction applied to cut geometry before it is encoded.
///
/// Two effects are stored separately so the operator can tell a scale error
/// from a mis-placed origin. `scale_x` and `scale_y` shrink or grow every
/// coordinate about the media origin, and `origin_x_mm` and `origin_y_mm`
/// shift the whole job after scaling. A value of one and zero is no
/// correction.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Calibration {
    /// Scale factor applied to X. One means the machine matches the preview.
    pub scale_x: f32,
    /// Scale factor applied to Y. One means the machine matches the preview.
    pub scale_y: f32,
    /// X shift applied after scaling, in millimetres.
    pub origin_x_mm: f32,
    /// Y shift applied after scaling, in millimetres.
    pub origin_y_mm: f32,
}

impl Default for Calibration {
    fn default() -> Self {
        Self::identity()
    }
}

impl Calibration {
    /// Returns the correction that leaves geometry unchanged.
    pub const fn identity() -> Self {
        Self {
            scale_x: 1.0,
            scale_y: 1.0,
            origin_x_mm: 0.0,
            origin_y_mm: 0.0,
        }
    }

    /// Returns whether this correction has no measurable effect.
    pub fn is_identity(&self) -> bool {
        let calibration = self.sanitized();
        (calibration.scale_x - 1.0).abs() <= IDENTITY_EPSILON
            && (calibration.scale_y - 1.0).abs() <= IDENTITY_EPSILON
            && calibration.origin_x_mm.abs() <= IDENTITY_EPSILON
            && calibration.origin_y_mm.abs() <= IDENTITY_EPSILON
    }

    /// Returns a copy with every value inside the range a profile may store.
    ///
    /// A non-finite scale becomes one, a non-finite offset becomes zero, the
    /// scale is clamped to `0.90..=1.10`, and the offsets are clamped to
    /// `-5..=5` millimetres. A correction this large is a machine fault, so
    /// the clamp keeps a bad measurement from turning into a ruined cut.
    pub fn sanitized(self) -> Self {
        Self {
            scale_x: finite_or(self.scale_x, 1.0).clamp(MIN_SCALE, MAX_SCALE),
            scale_y: finite_or(self.scale_y, 1.0).clamp(MIN_SCALE, MAX_SCALE),
            origin_x_mm: finite_or(self.origin_x_mm, 0.0).clamp(-MAX_ORIGIN_MM, MAX_ORIGIN_MM),
            origin_y_mm: finite_or(self.origin_y_mm, 0.0).clamp(-MAX_ORIGIN_MM, MAX_ORIGIN_MM),
        }
    }

    /// Scales every point about the origin, then shifts it by the offset.
    ///
    /// The correction is sanitized first, so a profile with a corrupt stored
    /// value cannot send a job outside the media. Path closure and point count
    /// are preserved, and an identity correction leaves the geometry
    /// untouched.
    pub fn apply(&self, polylines: &mut [Polyline]) {
        let calibration = self.sanitized();
        if calibration.is_identity() {
            return;
        }
        for polyline in polylines.iter_mut() {
            for point in &mut polyline.points {
                point.x = point.x * calibration.scale_x + calibration.origin_x_mm;
                point.y = point.y * calibration.scale_y + calibration.origin_y_mm;
            }
        }
    }
}

fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// Builds the calibration pattern for a machine profile.
///
/// The pattern is cut once on scrap media, measured with a ruler, and the
/// result is turned into a [`Calibration`] with [`solve_scale`] and
/// [`solve_origin`]. Every feature is a closed path, so the whole pattern is
/// continuous contours rather than lifted pen moves:
///
/// - A ruler frame around the page with 10 mm ticks along the top and left
///   edges, longer every 50 mm. The distance between the 0 mm and 100 mm
///   ticks measures the scale along each axis.
/// - Nested 100 mm and 50 mm squares in the centre. The outer square is the
///   primary scale reference, because a large span makes a small error
///   visible; the inner square confirms that the scale is uniform.
/// - A plus-shaped cross in the centre whose arms are 40 mm. The centre of the
///   cross is the origin reference, and a cut that misses it by a constant
///   amount is an origin offset.
/// - A 20 mm scale bar divided into 1 mm teeth near the bottom edge, which
///   confirms small spans and shows the tick direction.
///
/// The ticks run inward from the top and left edges only. If they appear on
/// the opposite edges, the machine is mirroring an axis; CutBear does not
/// detect mirroring automatically, so the operator records it with the
/// machine.
///
/// The pattern is laid out inside a page that fits the profile's cutting
/// area, with the page capped at [`MAX_PAGE_MM`] so a roll machine does not
/// produce a pattern that runs down the whole roll. All features scale down
/// with a small page, so a narrow machine still gets a complete pattern.
pub fn calibration_pattern(profile: &CutterProfile) -> CutJob {
    let media_width = finite_or(profile.max_media_width_mm, 584.0).max(1.0);
    let media_length = finite_or(profile.max_media_length_mm, 24_998.0).max(1.0);
    let margin = (media_width.min(media_length) * 0.05).clamp(0.5, 10.0);
    let page_width = (media_width - margin * 2.0).max(1.0);
    let page_height = (media_length - margin * 2.0).clamp(1.0, MAX_PAGE_MM);

    let span = page_width.min(page_height);
    let centre = Point::new(page_width * 0.5, page_height * 0.5);
    let outer_square = (span * 0.55).clamp(1.0, 100.0);
    let inner_square = (outer_square * 0.5).max(0.5);
    let arm = (span * 0.35).clamp(1.0, 40.0);

    let mut polylines = Vec::new();

    // Ruler frame and its inward ticks.
    polylines.push(closed_rect(0.0, 0.0, page_width, page_height));
    let tick_thickness = (span * 0.0015).clamp(0.4, 0.8);
    let short_tick = (span * 0.02).clamp(0.8, 4.0);
    let long_tick = (span * 0.03).clamp(1.0, 6.0);

    let mut index = 0;
    let mut x = 0.0;
    while x <= page_width + EPSILON_MM {
        let length = if index % RULER_LONG_EVERY == 0 {
            long_tick
        } else {
            short_tick
        };
        polylines.push(top_tick(x, page_height, length, tick_thickness, page_width));
        index += 1;
        x += RULER_STEP_MM;
    }

    let mut index = 0;
    let mut y = 0.0;
    while y <= page_height + EPSILON_MM {
        let length = if index % RULER_LONG_EVERY == 0 {
            long_tick
        } else {
            short_tick
        };
        polylines.push(left_tick(y, length, tick_thickness, page_height));
        index += 1;
        y += RULER_STEP_MM;
    }

    // Nested scale squares.
    polylines.push(closed_rect(
        centre.x - outer_square * 0.5,
        centre.y - outer_square * 0.5,
        centre.x + outer_square * 0.5,
        centre.y + outer_square * 0.5,
    ));
    polylines.push(closed_rect(
        centre.x - inner_square * 0.5,
        centre.y - inner_square * 0.5,
        centre.x + inner_square * 0.5,
        centre.y + inner_square * 0.5,
    ));

    // Origin cross and the small scale bar.
    let bar_half_width = (span * 0.007).clamp(0.5, 3.0).min(arm * 0.5);
    polylines.push(plus(centre, arm, bar_half_width));
    polylines.push(closed_rect(
        centre.x - arm,
        centre.y - bar_half_width * 0.4,
        centre.x + arm,
        centre.y + bar_half_width * 0.4,
    ));
    polylines.extend(scale_bar(
        centre.x,
        page_height,
        page_width,
        span,
        tick_thickness,
    ));

    CutJob::new(polylines, profile.default_settings())
}

/// Solves a scale correction from a measured span.
///
/// `nominal_width_mm` and `nominal_height_mm` are the pattern's claimed
/// dimensions and `measured_width_mm` and `measured_height_mm` are what the
/// cutter actually produced. The returned scale is nominal over measured, so
/// applying it shrinks geometry when the machine over-cuts and grows it when
/// the machine under-cuts.
///
/// Zero, negative, or non-finite spans return the identity correction instead
/// of a division by zero. The result is sanitized, so a measurement outside
/// the calibration range is clamped rather than trusted.
pub fn solve_scale(
    nominal_width_mm: f32,
    nominal_height_mm: f32,
    measured_width_mm: f32,
    measured_height_mm: f32,
) -> Calibration {
    if !nominal_width_mm.is_finite()
        || !nominal_height_mm.is_finite()
        || !measured_width_mm.is_finite()
        || !measured_height_mm.is_finite()
        || nominal_width_mm <= EPSILON_MM
        || nominal_height_mm <= EPSILON_MM
        || measured_width_mm <= EPSILON_MM
        || measured_height_mm <= EPSILON_MM
    {
        return Calibration::identity();
    }
    Calibration {
        scale_x: nominal_width_mm / measured_width_mm,
        scale_y: nominal_height_mm / measured_height_mm,
        origin_x_mm: 0.0,
        origin_y_mm: 0.0,
    }
    .sanitized()
}

/// Solves an origin correction from where a reference point landed.
///
/// `target_x_mm` and `target_y_mm` are where the cross centre should have
/// been cut and `measured_x_mm` and `measured_y_mm` are where it actually
/// landed. The returned shift is target minus measured, so applying it moves
/// the job back onto the media origin. The scale is left at one.
///
/// Non-finite measurements return the identity correction. The result is
/// sanitized, so an offset beyond the stored range is clamped.
pub fn solve_origin(
    target_x_mm: f32,
    target_y_mm: f32,
    measured_x_mm: f32,
    measured_y_mm: f32,
) -> Calibration {
    if !target_x_mm.is_finite()
        || !target_y_mm.is_finite()
        || !measured_x_mm.is_finite()
        || !measured_y_mm.is_finite()
    {
        return Calibration::identity();
    }
    Calibration {
        scale_x: 1.0,
        scale_y: 1.0,
        origin_x_mm: target_x_mm - measured_x_mm,
        origin_y_mm: target_y_mm - measured_y_mm,
    }
    .sanitized()
}

/// Describes a correction for the operator.
///
/// The notes say whether the scale is within 0.5 percent of nominal, whether
/// the origin correction exceeds 2 mm, and always remind the operator to
/// re-cut the pattern after saving a correction and to measure it again.
pub fn correction_notes(calibration: &Calibration, units: crate::CutUnits) -> Vec<String> {
    let calibration = calibration.sanitized();
    let mut notes = Vec::new();

    let deviation = (calibration.scale_x - 1.0)
        .abs()
        .max((calibration.scale_y - 1.0).abs());
    if deviation <= SCALE_TOLERANCE {
        notes.push(format!(
            "Scale is within 0.5 percent of nominal ({:.3} percent).",
            deviation * 100.0
        ));
    } else {
        notes.push(format!(
            "Scale is {:.3} percent from nominal; save the correction before the next cut.",
            deviation * 100.0
        ));
    }

    let origin = calibration
        .origin_x_mm
        .abs()
        .max(calibration.origin_y_mm.abs());
    if origin > ORIGIN_WARNING_MM {
        notes.push(format!(
            "The origin correction of {} exceeds {}; check the media origin and the cross before saving.",
            units.format_length(origin),
            units.format_length(ORIGIN_WARNING_MM)
        ));
    } else {
        notes.push(format!(
            "The origin correction of {} stays within {}.",
            units.format_length(origin),
            units.format_length(ORIGIN_WARNING_MM)
        ));
    }

    notes.push(
        "Re-cut the calibration pattern after saving a correction and measure it again."
            .to_string(),
    );
    notes
}

fn closed_rect(min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> Polyline {
    Polyline {
        points: vec![
            Point::new(min_x, min_y),
            Point::new(max_x, min_y),
            Point::new(max_x, max_y),
            Point::new(min_x, max_y),
        ],
        closed: true,
    }
}

fn top_tick(x: f32, page_height: f32, length: f32, thickness: f32, page_width: f32) -> Polyline {
    let left = (x - thickness * 0.5).clamp(0.0, page_width);
    let right = (x + thickness * 0.5).clamp(0.0, page_width);
    closed_rect(left, page_height - length, right, page_height)
}

fn left_tick(y: f32, length: f32, thickness: f32, page_height: f32) -> Polyline {
    let bottom = (y - thickness * 0.5).clamp(0.0, page_height);
    let top = (y + thickness * 0.5).clamp(0.0, page_height);
    closed_rect(0.0, bottom, length, top)
}

fn plus(centre: Point, arm_mm: f32, bar_half_width_mm: f32) -> Polyline {
    let arm = arm_mm.max(0.5);
    let half = bar_half_width_mm.clamp(0.2, arm * 0.5);
    let offsets = [
        (arm, -half),
        (arm, half),
        (half, half),
        (half, arm),
        (-half, arm),
        (-half, half),
        (-arm, half),
        (-arm, -half),
        (-half, -half),
        (-half, -arm),
        (half, -arm),
        (half, -half),
    ];
    Polyline {
        points: offsets
            .iter()
            .map(|(x, y)| Point::new(centre.x + x, centre.y + y))
            .collect(),
        closed: true,
    }
}

fn scale_bar(
    centre_x: f32,
    page_height: f32,
    page_width: f32,
    span: f32,
    thickness: f32,
) -> Vec<Polyline> {
    let bar_width = (page_width * 0.5).clamp(1.0, 20.0);
    let base_height = (span * 0.002).clamp(0.4, 1.0);
    let tooth = (span * 0.01).clamp(0.6, 3.0);
    let base_y = (page_height * 0.12).max(0.5);
    let left = (centre_x - bar_width * 0.5).clamp(0.0, (page_width - bar_width).max(0.0));

    let mut polylines = Vec::with_capacity(SCALE_BAR_DIVISIONS as usize + 2);
    polylines.push(closed_rect(
        left,
        base_y,
        left + bar_width,
        base_y + base_height,
    ));
    for index in 0..=SCALE_BAR_DIVISIONS {
        let x = left + bar_width * index as f32 / SCALE_BAR_DIVISIONS as f32;
        let tick_left = (x - thickness * 0.5).clamp(left, left + bar_width);
        let tick_right = (x + thickness * 0.5).clamp(left, left + bar_width);
        polylines.push(closed_rect(
            tick_left,
            base_y + base_height,
            tick_right,
            base_y + base_height + tooth,
        ));
    }
    polylines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Bounds;
    use crate::profile::CAMM1_CM24;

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

    fn side(polyline: &Polyline) -> f32 {
        Bounds::from_points(polyline.points.iter().copied())
            .map(|bounds| bounds.width())
            .unwrap_or(0.0)
    }

    #[test]
    fn identity_leaves_geometry_untouched() {
        let mut paths = vec![square(10.0)];
        let before = paths.clone();
        Calibration::identity().apply(&mut paths);
        assert_eq!(paths, before);
        assert!(Calibration::identity().is_identity());
    }

    #[test]
    fn one_percent_scale_error_is_corrected_to_the_nominal_size() {
        let calibration = solve_scale(100.0, 100.0, 101.0, 99.0);
        let mut paths = vec![square(100.0)];
        calibration.apply(&mut paths);

        // The machine over-cuts X by one percent and under-cuts Y, so the
        // corrected geometry multiplied by the measured ratio returns to the
        // nominal 100 mm square.
        let measured_x = 101.0 / 100.0;
        let measured_y = 99.0 / 100.0;
        let bounds = Bounds::from_points(paths[0].points.iter().copied()).unwrap();
        assert!((bounds.width() * measured_x - 100.0).abs() < 0.01);
        assert!((bounds.height() * measured_y - 100.0).abs() < 0.01);
        assert!(paths[0].closed);
    }

    #[test]
    fn measured_nominal_returns_the_identity_scale() {
        let calibration = solve_scale(100.0, 50.0, 100.0, 50.0);
        assert!(calibration.is_identity());
        assert_eq!(calibration.origin_x_mm, 0.0);
    }

    #[test]
    fn a_zero_or_non_finite_span_returns_the_identity() {
        assert!(solve_scale(0.0, 100.0, 0.0, 100.0).is_identity());
        assert!(solve_scale(100.0, 100.0, f32::NAN, 100.0).is_identity());
        assert!(solve_scale(100.0, 100.0, 100.0, f32::INFINITY).is_identity());
    }

    #[test]
    fn origin_correction_moves_the_measured_point_onto_the_target() {
        let calibration = solve_origin(10.0, 10.0, 12.0, 8.0);
        let mut paths = vec![Polyline {
            points: vec![Point::new(12.0, 8.0)],
            closed: false,
        }];
        calibration.apply(&mut paths);
        assert_eq!(paths[0].points[0].x, 10.0);
        assert_eq!(paths[0].points[0].y, 10.0);
        assert_eq!(calibration.scale_x, 1.0);
    }

    #[test]
    fn sanitization_replaces_nan_and_clamps_the_range() {
        let calibration = Calibration {
            scale_x: f32::NAN,
            scale_y: 2.0,
            origin_x_mm: f32::NAN,
            origin_y_mm: 100.0,
        }
        .sanitized();
        assert_eq!(calibration.scale_x, 1.0);
        assert_eq!(calibration.scale_y, MAX_SCALE);
        assert_eq!(calibration.origin_x_mm, 0.0);
        assert_eq!(calibration.origin_y_mm, MAX_ORIGIN_MM);
    }

    #[test]
    fn the_pattern_fits_the_cm24_media() {
        let job = calibration_pattern(&CAMM1_CM24);
        assert_eq!(job.settings, CAMM1_CM24.default_settings());
        assert!(job.polylines.len() >= 40);
        for path in &job.polylines {
            assert!(path.closed);
            assert!(path.points.len() >= 2);
            for point in &path.points {
                assert!(point.x.is_finite() && point.y.is_finite());
                assert!(point.x >= 0.0 && point.y >= 0.0);
                assert!(point.x <= CAMM1_CM24.max_media_width_mm);
                assert!(point.y <= CAMM1_CM24.max_media_length_mm);
            }
        }
        let bounds = Bounds::from_polylines(&job.polylines).unwrap();
        assert!(bounds.width() <= CAMM1_CM24.max_media_width_mm);
        assert!(bounds.height() <= CAMM1_CM24.max_media_length_mm);
    }

    #[test]
    fn the_pattern_has_a_frame_nested_squares_and_a_cross() {
        let job = calibration_pattern(&CAMM1_CM24);
        let paths = &job.polylines;
        let overall = Bounds::from_polylines(paths).unwrap();

        let frame = paths.iter().find_map(|path| {
            let bounds = Bounds::from_points(path.points.iter().copied())?;
            (path.points.len() == 4 && bounds == overall).then_some(bounds)
        });
        assert!(frame.is_some());
        assert!(paths.iter().any(|path| {
            path.points.len() == 4
                && (side(path) - 100.0).abs() < 0.01
                && Bounds::from_points(path.points.iter().copied())
                    .unwrap()
                    .height()
                    > 90.0
        }));
        assert!(
            paths
                .iter()
                .any(|path| { path.points.len() == 4 && (side(path) - 50.0).abs() < 0.01 })
        );
        let cross = paths
            .iter()
            .find(|path| path.points.len() == 12)
            .expect("the pattern has a plus-shaped cross");
        let bounds = Bounds::from_points(cross.points.iter().copied()).unwrap();
        assert!((bounds.width() - 80.0).abs() < 0.01);
        assert!((bounds.height() - 80.0).abs() < 0.01);
    }

    #[test]
    fn the_pattern_is_deterministic() {
        let a = calibration_pattern(&CAMM1_CM24);
        let b = calibration_pattern(&CAMM1_CM24);
        assert_eq!(a.polylines, b.polylines);
    }

    #[test]
    fn notes_flag_an_out_of_tolerance_scale() {
        let on_target = correction_notes(
            &solve_scale(100.0, 100.0, 100.0, 100.0),
            crate::CutUnits::Millimeters,
        );
        assert!(on_target[0].contains("within 0.5 percent"));
        let off_target = correction_notes(
            &solve_scale(100.0, 100.0, 92.0, 100.0),
            crate::CutUnits::Millimeters,
        );
        assert!(off_target[0].contains("from nominal"));
        let shifted = correction_notes(
            &solve_origin(10.0, 10.0, 15.0, 10.0),
            crate::CutUnits::Millimeters,
        );
        assert!(shifted[1].contains("exceeds 2 mm"));
        assert!(
            on_target
                .last()
                .is_some_and(|note| note.contains("Re-cut the calibration pattern"))
        );
    }
}
