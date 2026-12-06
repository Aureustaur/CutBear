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
//!
//! A scan of the printed sheet cannot replace those measurements. A flatbed
//! scan's origin and rotation have nothing to do with the cutter bed, so where
//! the sheet sits in the cutter is still the operator's two typed marks.
//! [`detect_marks`] reads the four printed crosses from a greyscale scan and
//! [`check_print`] compares the print's own size and shape with the artwork,
//! which is what a scan can honestly report. No camera or cutter sensor is
//! involved; the scan is an ordinary image file.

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

/// Largest scan the detector accepts, in pixels.
pub const MAX_SCAN_PIXELS: usize = 80_000_000;
/// Resolution assumed when a caller has no better number, in dots per inch.
pub const DEFAULT_SCAN_DPI: f32 = 300.0;

const SCAN_MM_PER_INCH: f32 = 25.4;
const MIN_SCAN_DPI: f32 = 30.0;
const MAX_SCAN_DPI: f32 = 2400.0;
/// Shortest side of a cross bounding box, in pixels.
const MIN_MARK_PX: usize = 5;
/// Fraction of a cross bounding box that is inked. A thin printed cross fills
/// very little of it; a filled square, glyph, or blob fills most of it.
const MIN_CROSS_FILL: f32 = 0.015;
const MAX_CROSS_FILL: f32 = 0.75;
/// Widest accepted bounding-box aspect of a cross.
const MAX_CROSS_ASPECT: f32 = 1.8;
/// Most pixels one connected component may hold before it is dismissed as
/// artwork instead of a mark.
const MAX_MARK_AREA: usize = 250_000;
/// Most marks kept as candidates, so a noisy scan cannot grow without bound.
const MAX_CANDIDATES: usize = 64;
/// Share of a cross bounding box the centre row and column must span.
const MIN_CROSS_ARM_RATIO: f32 = 0.6;
/// Largest out-of-square difference between opposite sides of the four marks,
/// as a fraction of the longer side.
const MAX_QUAD_SKEW: f32 = 0.15;

/// A greyscale scan of a printed sheet.
///
/// Pixels are one byte per pixel and run row by row from the top of the
/// image, the way a flatbed scanner or a phone camera hands them over.
pub struct ScanImage<'a> {
    /// Scan width, in pixels.
    pub width: usize,
    /// Scan height, in pixels.
    pub height: usize,
    /// Luminance, `width * height` bytes, rows from the top.
    pub pixels: &'a [u8],
    /// Scanner resolution, in dots per inch.
    pub dpi: f32,
}

/// Finds the four registration crosses in a scan of the printed sheet.
///
/// Dark connected shapes that look like a cross with empty corners are kept
/// and the outermost four become the sheet corners. The marks come back in
/// cutter order — lower left, lower right, upper right, upper left — in
/// millimetres from the scan's lower-left corner with y pointing up, so a
/// sheet scanned in the cutter's frame reads in cutter coordinates.
///
/// The marks must be the outermost cross shapes on the sheet, and the sheet
/// must be scanned flat: a shape that is part of the artwork is only taken
/// for a mark when nothing else sits further out.
pub fn detect_marks(scan: &ScanImage<'_>) -> Result<[Point; 4], ScanError> {
    if scan.width == 0 || scan.height == 0 {
        return Err(ScanError::Empty);
    }
    let pixels = scan
        .width
        .checked_mul(scan.height)
        .ok_or(ScanError::TooLarge { pixels: usize::MAX })?;
    if pixels > MAX_SCAN_PIXELS {
        return Err(ScanError::TooLarge { pixels });
    }
    if scan.pixels.len() != pixels {
        return Err(ScanError::SizeMismatch {
            expected: pixels,
            found: scan.pixels.len(),
        });
    }
    if !scan.dpi.is_finite() || !(MIN_SCAN_DPI..=MAX_SCAN_DPI).contains(&scan.dpi) {
        return Err(ScanError::BadDpi { dpi: scan.dpi });
    }
    let Some(threshold) = otsu_threshold(scan.pixels) else {
        return Err(ScanError::NoMarks);
    };
    let candidates = find_crosses(scan, threshold);
    pick_corners(&candidates)
}

/// The two lower marks, left then right, that the two-point correction uses.
///
/// [`detect_marks`] already returns the marks in this order, so this is for a
/// caller holding a mark array from another source.
pub fn lower_marks(marks: [Point; 4]) -> (Point, Point) {
    let mut sorted = marks;
    sorted.sort_by(|a, b| a.y.total_cmp(&b.y));
    let (first, second) = (sorted[0], sorted[1]);
    if first.x <= second.x {
        (first, second)
    } else {
        (second, first)
    }
}

/// Largest printed-shape deviation before two-point alignment is called
/// unreliable, in millimetres.
pub const MAX_PRINT_DEVIATION_MM: f32 = 1.0;

/// What a scan measures about the print itself.
///
/// Only the printed sheet's size and shape are reported. The scan's origin,
/// rotation, and paper placement are unknown, so nothing here is expressed in
/// machine coordinates and nothing here can replace the operator's two typed
/// marks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrintCheck {
    /// Printed distance as a fraction of the artwork's, at the stated scan
    /// resolution.
    pub scale: f32,
    /// Worst disagreement between one printed mark distance and the artwork's,
    /// in millimetres, after the print's overall size is removed.
    pub deviation_mm: f32,
}

impl PrintCheck {
    /// Whether the print is square enough for two-point alignment.
    pub fn is_within_tolerance(&self) -> bool {
        self.deviation_mm <= MAX_PRINT_DEVIATION_MM
    }
}

/// Compares the four printed marks with the artwork's four marks.
///
/// The six mark-to-mark distances are compared after one overall size is
/// removed, so the reading is blind to where the sheet sat in the scanner and
/// how it was turned; only the print's own size and shape come back. A sheet
/// whose printed marks are farther apart or closer together than the artwork's
/// without changing shape reports as a size difference, which is what a wrong
/// scan resolution looks like.
pub fn check_print(artwork: [Point; 4], scanned: [Point; 4]) -> Result<PrintCheck, PrintCutError> {
    for point in artwork.into_iter().chain(scanned) {
        if !point.x.is_finite() || !point.y.is_finite() {
            return Err(PrintCutError::NotFinite);
        }
    }
    let artwork_gaps = mark_gaps(artwork);
    let printed_gaps = mark_gaps(scanned);
    let artwork_span = artwork_gaps.iter().copied().fold(0.0, f32::max);
    let printed_span = printed_gaps.iter().copied().fold(0.0, f32::max);
    if artwork_span < MIN_MARK_SPACING_MM || printed_span < MIN_MARK_SPACING_MM {
        return Err(PrintCutError::MarksTooClose {
            spacing_mm: artwork_span.min(printed_span),
        });
    }
    let square: f32 = artwork_gaps.iter().map(|gap| gap * gap).sum();
    let cross: f32 = artwork_gaps
        .iter()
        .zip(&printed_gaps)
        .map(|(artwork, printed)| artwork * printed)
        .sum();
    let scale = cross / square;
    if !scale.is_finite() || (scale - 1.0).abs() > MAX_MARK_SCALE {
        return Err(PrintCutError::ScaleOutOfRange { scale });
    }
    let deviation_mm = artwork_gaps
        .iter()
        .zip(&printed_gaps)
        .map(|(artwork, printed)| (artwork * scale - printed).abs())
        .fold(0.0, f32::max);
    Ok(PrintCheck {
        scale,
        deviation_mm,
    })
}

/// The six distances between four marks, always in the same order.
fn mark_gaps(marks: [Point; 4]) -> [f32; 6] {
    [
        distance(marks[0], marks[1]),
        distance(marks[0], marks[2]),
        distance(marks[0], marks[3]),
        distance(marks[1], marks[2]),
        distance(marks[1], marks[3]),
        distance(marks[2], marks[3]),
    ]
}

/// Threshold between paper and ink, or `None` for an image of one tone.
fn otsu_threshold(pixels: &[u8]) -> Option<u8> {
    let mut histogram = [0u64; 256];
    for &pixel in pixels {
        histogram[usize::from(pixel)] += 1;
    }
    let total = pixels.len() as f64;
    let sum: f64 = histogram
        .iter()
        .enumerate()
        .map(|(value, &count)| value as f64 * count as f64)
        .sum();
    let (mut weight_dark, mut sum_dark) = (0.0f64, 0.0f64);
    let (mut best_variance, mut best) = (0.0f64, 0u8);
    for (value, &count) in histogram.iter().enumerate() {
        weight_dark += count as f64;
        if weight_dark <= 0.0 {
            continue;
        }
        let weight_light = total - weight_dark;
        if weight_light <= 0.0 {
            break;
        }
        sum_dark += value as f64 * count as f64;
        let mean_dark = sum_dark / weight_dark;
        let mean_light = (sum - sum_dark) / weight_light;
        let variance = weight_dark * weight_light * (mean_dark - mean_light).powi(2);
        if variance > best_variance {
            best_variance = variance;
            best = value as u8;
        }
    }
    if best_variance <= 0.0 {
        None
    } else {
        Some(best.saturating_add(1))
    }
}

/// Every cross-shaped dark component, in millimetres from the lower left.
fn find_crosses(scan: &ScanImage<'_>, threshold: u8) -> Vec<Point> {
    let (width, height) = (scan.width, scan.height);
    let mut seen = vec![false; width * height];
    let mut marks = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut body: Vec<(usize, usize)> = Vec::new();
    for start in 0..width * height {
        if seen[start] || scan.pixels[start] >= threshold {
            continue;
        }
        seen[start] = true;
        stack.clear();
        body.clear();
        stack.push(start);
        let mut area = Bounds2::empty();
        let mut oversized = false;
        while let Some(index) = stack.pop() {
            let (x, y) = (index % width, index / width);
            area.include(x, y);
            if body.len() < MAX_MARK_AREA {
                body.push((x, y));
            } else {
                oversized = true;
            }
            for (nx, ny) in [
                (x.wrapping_sub(1), y),
                (x + 1, y),
                (x, y.wrapping_sub(1)),
                (x, y + 1),
            ] {
                if nx >= width || ny >= height {
                    continue;
                }
                let neighbour = ny * width + nx;
                if seen[neighbour] || scan.pixels[neighbour] >= threshold {
                    continue;
                }
                seen[neighbour] = true;
                stack.push(neighbour);
            }
        }
        if oversized {
            continue;
        }
        if let Some(mark) = cross_centre(scan, threshold, &body, area) {
            marks.push(mark);
            if marks.len() >= MAX_CANDIDATES {
                break;
            }
        }
    }
    marks
}

/// Bounding box of one connected component.
#[derive(Clone, Copy)]
struct Bounds2 {
    min_x: usize,
    max_x: usize,
    min_y: usize,
    max_y: usize,
    empty: bool,
}

impl Bounds2 {
    fn empty() -> Self {
        Self {
            min_x: usize::MAX,
            max_x: 0,
            min_y: usize::MAX,
            max_y: 0,
            empty: true,
        }
    }

    fn include(&mut self, x: usize, y: usize) {
        self.min_x = self.min_x.min(x);
        self.max_x = self.max_x.max(x);
        self.min_y = self.min_y.min(y);
        self.max_y = self.max_y.max(y);
        self.empty = false;
    }

    fn width(self) -> usize {
        self.max_x - self.min_x + 1
    }

    fn height(self) -> usize {
        self.max_y - self.min_y + 1
    }
}

/// Centre of one component in millimetres, when it looks like a cross.
fn cross_centre(
    scan: &ScanImage<'_>,
    threshold: u8,
    body: &[(usize, usize)],
    area: Bounds2,
) -> Option<Point> {
    if area.empty {
        return None;
    }
    let (width, height) = (area.width(), area.height());
    if width < MIN_MARK_PX || height < MIN_MARK_PX {
        return None;
    }
    let aspect = width as f32 / height as f32;
    if !(1.0 / MAX_CROSS_ASPECT..=MAX_CROSS_ASPECT).contains(&aspect) {
        return None;
    }
    let fill = body.len() as f32 / (width * height) as f32;
    if !(MIN_CROSS_FILL..=MAX_CROSS_FILL).contains(&fill) {
        return None;
    }
    // Empty corners separate a cross from a square, a glyph, or a blob.
    for (x, y) in [
        (area.min_x, area.min_y),
        (area.max_x, area.min_y),
        (area.min_x, area.max_y),
        (area.max_x, area.max_y),
    ] {
        if scan.pixels[y * scan.width + x] < threshold {
            return None;
        }
    }
    let centre = ((area.min_x + area.max_x) / 2, (area.min_y + area.max_y) / 2);
    if scan.pixels[centre.1 * scan.width + centre.0] >= threshold {
        return None;
    }
    let across = body
        .iter()
        .filter(|(x, y)| *y == centre.1 && (area.min_x..=area.max_x).contains(x))
        .count();
    let down = body
        .iter()
        .filter(|(x, y)| *x == centre.0 && (area.min_y..=area.max_y).contains(y))
        .count();
    let across_ratio = across as f32 / (width as f32);
    let down_ratio = down as f32 / (height as f32);
    if across_ratio < MIN_CROSS_ARM_RATIO || down_ratio < MIN_CROSS_ARM_RATIO {
        return None;
    }
    let mm = SCAN_MM_PER_INCH / scan.dpi;
    Some(Point::new(
        (centre.0 as f32 + 0.5) * mm,
        (scan.height as f32 - (centre.1 as f32 + 0.5)) * mm,
    ))
}

/// The four corner marks of a candidate set, in cutter order.
fn pick_corners(candidates: &[Point]) -> Result<[Point; 4], ScanError> {
    if candidates.len() < 4 {
        return Err(ScanError::NeedFourMarks {
            found: candidates.len(),
        });
    }
    let corners = [
        candidates[arg_best(candidates, |point| point.x + point.y, true)],
        candidates[arg_best(candidates, |point| point.x - point.y, false)],
        candidates[arg_best(candidates, |point| point.x + point.y, false)],
        candidates[arg_best(candidates, |point| point.x - point.y, true)],
    ];
    for (index, mark) in corners.iter().enumerate() {
        if corners[index + 1..]
            .iter()
            .any(|other| other.approx_eq(*mark))
        {
            return Err(ScanError::NeedFourMarks {
                found: candidates.len(),
            });
        }
    }
    let [lower_left, lower_right, upper_right, upper_left] = corners;
    let bottom = distance(lower_left, lower_right);
    let top = distance(upper_left, upper_right);
    let left = distance(lower_left, upper_left);
    let right = distance(lower_right, upper_right);
    let horizontal = (bottom - top).abs() / bottom.max(top).max(1.0e-4);
    let vertical = (left - right).abs() / left.max(right).max(1.0e-4);
    let skew = horizontal.max(vertical);
    if skew > MAX_QUAD_SKEW {
        return Err(ScanError::NotRectangular { skew });
    }
    Ok(corners)
}

fn arg_best(points: &[Point], key: impl Fn(Point) -> f32, lowest: bool) -> usize {
    let mut best = 0;
    let mut best_value = key(points[0]);
    for (index, point) in points.iter().enumerate().skip(1) {
        let value = key(*point);
        let better = if lowest {
            value < best_value
        } else {
            value > best_value
        };
        if better {
            best = index;
            best_value = value;
        }
    }
    best
}

/// Why a scan could not supply the registration marks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScanError {
    /// The scan has no pixels.
    Empty,
    /// The scan is larger than the detector accepts.
    TooLarge {
        /// Pixel count of the scan.
        pixels: usize,
    },
    /// The pixel buffer does not match the stated size.
    SizeMismatch {
        /// Bytes the stated size needs.
        expected: usize,
        /// Bytes handed over.
        found: usize,
    },
    /// The scan resolution is missing or outside the accepted range.
    BadDpi {
        /// Stated resolution, in dots per inch.
        dpi: f32,
    },
    /// The scan has no dark shape to measure.
    NoMarks,
    /// Fewer than four cross-shaped marks were found.
    NeedFourMarks {
        /// Marks that looked usable.
        found: usize,
    },
    /// The four marks are out of square by more than is plausible.
    NotRectangular {
        /// Longer side minus shorter side, as a fraction of the longer one.
        skew: f32,
    },
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(out, "The scan is empty"),
            Self::TooLarge { pixels } => write!(
                out,
                "The scan is {pixels} pixels; the limit is {MAX_SCAN_PIXELS}"
            ),
            Self::SizeMismatch { expected, found } => write!(
                out,
                "The scan says {expected} bytes but carries {found}; the image is damaged"
            ),
            Self::BadDpi { dpi } => write!(
                out,
                "Enter the scan resolution in dots per inch; {dpi:.0} is outside {MIN_SCAN_DPI:.0} to {MAX_SCAN_DPI:.0}"
            ),
            Self::NoMarks => write!(out, "No dark registration marks were found in the scan"),
            Self::NeedFourMarks { found } => write!(
                out,
                "Found {found} registration mark(s) instead of four; scan the whole printed sheet"
            ),
            Self::NotRectangular { skew } => write!(
                out,
                "The four marks are {:.0}% out of square; scan the sheet flat and try again",
                skew * 100.0
            ),
        }
    }
}

impl std::error::Error for ScanError {}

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

    const SCAN_DPI: f32 = 300.0;
    const SCAN_MM: f32 = 25.4 / SCAN_DPI;

    fn blank(width: usize, height: usize) -> Vec<u8> {
        vec![255; width * height]
    }

    fn ink(pixels: &mut [u8], width: usize, height: usize, x: isize, y: isize) {
        if x < 0 || y < 0 || x >= width as isize || y >= height as isize {
            return;
        }
        pixels[y as usize * width + x as usize] = 0;
    }

    fn cross(
        pixels: &mut [u8],
        width: usize,
        height: usize,
        x: isize,
        y: isize,
        arm: isize,
        thickness: isize,
    ) {
        for offset in -arm..=arm {
            for line in 0..thickness {
                let shift = line - thickness / 2;
                ink(pixels, width, height, x + offset, y + shift);
                ink(pixels, width, height, x + shift, y + offset);
            }
        }
    }

    fn sheet_with_corners(width: usize, height: usize) -> Vec<u8> {
        let mut pixels = blank(width, height);
        for (x, y) in [(100, 100), (500, 100), (100, 700), (500, 700)] {
            cross(&mut pixels, width, height, x, y, 35, 3);
        }
        pixels
    }

    #[test]
    fn a_scan_returns_the_four_crosses_in_cutter_order() {
        let (width, height) = (600, 800);
        let pixels = sheet_with_corners(width, height);
        let scan = ScanImage {
            width,
            height,
            pixels: &pixels,
            dpi: SCAN_DPI,
        };

        let marks = detect_marks(&scan).expect("four crosses");

        assert!(close(marks[0].x, 100.5 * SCAN_MM));
        assert!(close(marks[0].y, (height as f32 - 700.5) * SCAN_MM));
        assert!(close(marks[1].x, 500.5 * SCAN_MM));
        assert!(close(marks[1].y, (height as f32 - 700.5) * SCAN_MM));
        assert!(close(marks[2].x, 500.5 * SCAN_MM));
        assert!(close(marks[2].y, (height as f32 - 100.5) * SCAN_MM));
        assert!(close(marks[3].x, 100.5 * SCAN_MM));
        assert!(close(marks[3].y, (height as f32 - 100.5) * SCAN_MM));
    }

    #[test]
    fn a_hairline_cross_is_still_a_mark() {
        let (width, height) = (600, 800);
        let mut pixels = blank(width, height);
        for (x, y) in [(100, 100), (500, 100), (100, 700), (500, 700)] {
            cross(&mut pixels, width, height, x, y, 35, 1);
        }
        let scan = ScanImage {
            width,
            height,
            pixels: &pixels,
            dpi: SCAN_DPI,
        };

        assert_eq!(detect_marks(&scan).map(|marks| marks.len()), Ok(4));
    }

    #[test]
    fn artwork_shapes_do_not_pass_for_marks() {
        let (width, height) = (600, 800);
        let mut pixels = sheet_with_corners(width, height);
        // A filled square and a T are both darker, larger, and closer to the
        // middle than the crosses, and neither may be measured.
        for y in 400..440 {
            for x in 280..320 {
                ink(&mut pixels, width, height, x, y);
            }
        }
        for x in 250..350 {
            for y in 250..255 {
                ink(&mut pixels, width, height, x, y);
            }
        }
        for y in 250..310 {
            for x in 297..303 {
                ink(&mut pixels, width, height, x, y);
            }
        }
        let scan = ScanImage {
            width,
            height,
            pixels: &pixels,
            dpi: SCAN_DPI,
        };

        let marks = detect_marks(&scan).expect("the crosses are the outermost marks");

        assert!(close(marks[0].x, 100.5 * SCAN_MM));
        assert!(close(marks[2].x, 500.5 * SCAN_MM));
    }

    #[test]
    fn a_blank_scan_has_no_marks() {
        let pixels = blank(600, 800);
        let scan = ScanImage {
            width: 600,
            height: 800,
            pixels: &pixels,
            dpi: SCAN_DPI,
        };

        assert_eq!(detect_marks(&scan), Err(ScanError::NoMarks));
    }

    #[test]
    fn a_missing_corner_is_reported() {
        let (width, height) = (600, 800);
        let mut pixels = blank(width, height);
        for (x, y) in [(100, 100), (500, 100), (100, 700)] {
            cross(&mut pixels, width, height, x, y, 35, 3);
        }
        let scan = ScanImage {
            width,
            height,
            pixels: &pixels,
            dpi: SCAN_DPI,
        };

        assert_eq!(
            detect_marks(&scan),
            Err(ScanError::NeedFourMarks { found: 3 })
        );
    }

    #[test]
    fn a_sheet_that_is_not_square_is_refused() {
        let (width, height) = (600, 800);
        let mut pixels = blank(width, height);
        for (x, y) in [(100, 100), (500, 100), (500, 700), (200, 700)] {
            cross(&mut pixels, width, height, x, y, 35, 3);
        }
        let scan = ScanImage {
            width,
            height,
            pixels: &pixels,
            dpi: SCAN_DPI,
        };

        assert!(matches!(
            detect_marks(&scan),
            Err(ScanError::NotRectangular { .. })
        ));
    }

    #[test]
    fn unusable_scans_are_refused() {
        let pixels = blank(10, 10);
        assert_eq!(
            detect_marks(&ScanImage {
                width: 0,
                height: 0,
                pixels: &pixels,
                dpi: SCAN_DPI,
            }),
            Err(ScanError::Empty)
        );
        assert_eq!(
            detect_marks(&ScanImage {
                width: 10,
                height: 10,
                pixels: &pixels[..50],
                dpi: SCAN_DPI,
            }),
            Err(ScanError::SizeMismatch {
                expected: 100,
                found: 50,
            })
        );
        assert_eq!(
            detect_marks(&ScanImage {
                width: 10,
                height: 10,
                pixels: &pixels,
                dpi: 0.0,
            }),
            Err(ScanError::BadDpi { dpi: 0.0 })
        );
    }

    #[test]
    fn the_lower_pair_is_the_two_bottom_marks() {
        let marks = [
            Point::new(10.0, 10.0),
            Point::new(110.0, 10.0),
            Point::new(110.0, 80.0),
            Point::new(10.0, 80.0),
        ];

        let (left, right) = lower_marks(marks);

        assert!(close(left.x, 10.0));
        assert!(close(left.y, 10.0));
        assert!(close(right.x, 110.0));
        assert!(close(right.y, 10.0));
    }

    fn artwork_marks() -> [Point; 4] {
        [
            Point::new(0.0, 0.0),
            Point::new(200.0, 0.0),
            Point::new(200.0, 150.0),
            Point::new(0.0, 150.0),
        ]
    }

    #[test]
    fn a_matching_print_has_no_deviation() {
        let artwork = artwork_marks();

        let check = check_print(artwork, artwork).expect("the print matches");

        assert!(close(check.scale, 1.0));
        assert!(close(check.deviation_mm, 0.0));
        assert!(check.is_within_tolerance());
    }

    #[test]
    fn the_scan_frame_does_not_change_the_reading() {
        let artwork = artwork_marks();
        // The same print, turned and shifted in the scanner. Where the sheet
        // sat has nothing to do with the cutter, so the reading is unchanged.
        let (sin, cos) = 0.7f32.sin_cos();
        let scanned = artwork.map(|point| {
            Point::new(
                40.0 + point.x * cos - point.y * sin,
                25.0 + point.x * sin + point.y * cos,
            )
        });

        let check = check_print(artwork, scanned).expect("the print matches");

        assert!(close(check.scale, 1.0));
        assert!(check.deviation_mm < 0.01);
        assert!(check.is_within_tolerance());
    }

    #[test]
    fn a_uniformly_larger_print_reads_as_size_not_shape() {
        let artwork = artwork_marks();
        let scanned = artwork.map(|point| Point::new(point.x * 1.02, point.y * 1.02));

        let check = check_print(artwork, scanned).expect("the print matches");

        assert!((check.scale - 1.02).abs() < 1.0e-3, "scale {}", check.scale);
        assert!(
            check.deviation_mm < 0.05,
            "deviation {}",
            check.deviation_mm
        );
    }

    #[test]
    fn a_stretched_print_is_out_of_shape() {
        let artwork = artwork_marks();
        // The paper grew 4% across only, so the far corner drifts.
        let scanned = artwork.map(|point| Point::new(point.x * 1.04, point.y));

        let check = check_print(artwork, scanned).expect("the print matches");

        assert!(
            check.deviation_mm > MAX_PRINT_DEVIATION_MM,
            "deviation {}",
            check.deviation_mm
        );
        assert!(!check.is_within_tolerance());
    }

    #[test]
    fn marks_too_close_together_cannot_be_checked() {
        let tiny = [
            Point::new(0.0, 0.0),
            Point::new(2.0, 0.0),
            Point::new(2.0, 2.0),
            Point::new(0.0, 2.0),
        ];

        assert!(matches!(
            check_print(tiny, tiny),
            Err(PrintCutError::MarksTooClose { .. })
        ));
    }
}
