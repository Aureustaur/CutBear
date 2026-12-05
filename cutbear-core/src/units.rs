//! Display units for lengths and speeds.
//!
//! Cutter geometry and every stored value stay in millimetres. These helpers
//! only format values for display and convert typed values back, so a
//! preflight finding, a field beside it, and the CLI all quote the same
//! units.

use serde::{Deserialize, Serialize};

/// Display units for linear measurements.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CutUnits {
    /// Millimetres.
    #[default]
    Millimeters,
    /// Inches.
    Inches,
}

impl CutUnits {
    /// Millimetres in one inch.
    pub const MM_PER_INCH: f32 = 25.4;

    /// Stable key used in saved settings and on the command line.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Millimeters => "millimeters",
            Self::Inches => "inches",
        }
    }

    /// Short label for a unit selector.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Millimeters => "mm",
            Self::Inches => "in",
        }
    }

    /// Unit suffix shown after a length.
    pub const fn suffix(self) -> &'static str {
        match self {
            Self::Millimeters => "mm",
            Self::Inches => "in",
        }
    }

    /// Unit suffix shown after a speed.
    pub const fn speed_suffix(self) -> &'static str {
        match self {
            Self::Millimeters => "mm/s",
            Self::Inches => "in/s",
        }
    }

    /// Reads a saved or typed unit key.
    pub fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "mm" | "millimeter" | "millimeters" | "metric" => Some(Self::Millimeters),
            "in" | "inch" | "inches" | "imperial" => Some(Self::Inches),
            _ => None,
        }
    }

    /// Converts a displayed length into millimetres.
    pub fn to_mm(self, value: f32) -> f32 {
        match self {
            Self::Millimeters => value,
            Self::Inches => value * Self::MM_PER_INCH,
        }
    }

    /// Converts millimetres into the displayed length.
    pub fn from_mm(self, millimetres: f32) -> f32 {
        match self {
            Self::Millimeters => millimetres,
            Self::Inches => millimetres / Self::MM_PER_INCH,
        }
    }

    /// Formats a length in the selected units, without the unit suffix.
    ///
    /// Millimetres keep two decimals and inches keep three, and trailing
    /// zeros are removed, so a whole value reads as a whole number.
    pub fn format_length_value(self, millimetres: f32) -> String {
        let value = self.from_mm(millimetres);
        let decimals = match self {
            Self::Millimeters => 2,
            Self::Inches => 3,
        };
        trim_decimal(format!("{value:.decimals$}"))
    }

    /// Formats a millimetre length with the selected unit suffix.
    pub fn format_length(self, millimetres: f32) -> String {
        format!(
            "{} {}",
            self.format_length_value(millimetres),
            self.suffix()
        )
    }

    /// Formats a width and height with one shared unit suffix.
    pub fn format_pair(self, width_mm: f32, height_mm: f32) -> String {
        format!(
            "{} x {} {}",
            self.format_length_value(width_mm),
            self.format_length_value(height_mm),
            self.suffix()
        )
    }

    /// Formats a cutter speed in the selected units. Speeds are stored in
    /// millimetres per second.
    pub fn format_speed(self, millimetres_per_second: f32) -> String {
        let value = self.from_mm(millimetres_per_second);
        let decimals = match self {
            Self::Millimeters => 0,
            Self::Inches => 1,
        };
        format!(
            "{} {}",
            trim_decimal(format!("{value:.decimals$}")),
            self.speed_suffix()
        )
    }

    /// Reads a typed length in the selected units and returns millimetres.
    ///
    /// An explicit `mm` or `in` suffix on the text wins over the selected
    /// unit, so a pasted value keeps its meaning. Negative or non-finite
    /// values are rejected.
    pub fn parse_length(self, text: &str) -> Option<f32> {
        let text = text.trim();
        let lowered = text.to_ascii_lowercase();
        let (number, units) = if let Some(number) = lowered.strip_suffix("mm") {
            (number, Self::Millimeters)
        } else if let Some(number) = lowered.strip_suffix("in") {
            (number, Self::Inches)
        } else {
            (lowered.as_str(), self)
        };
        let value = number.trim().parse::<f32>().ok()?;
        if !value.is_finite() || value < 0.0 {
            return None;
        }
        Some(units.to_mm(value))
    }
}

fn trim_decimal(text: String) -> String {
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_switch_between_millimetres_and_inches() {
        assert_eq!(CutUnits::Millimeters.format_length(254.0), "254 mm");
        assert_eq!(CutUnits::Inches.format_length(254.0), "10 in");
        assert_eq!(CutUnits::Inches.format_length(6.35), "0.25 in");
        assert_eq!(CutUnits::Inches.format_pair(254.0, 508.0), "10 x 20 in");
        assert_eq!(
            CutUnits::Millimeters.format_pair(584.0, 400.0),
            "584 x 400 mm"
        );
    }

    #[test]
    fn speeds_switch_between_millimetres_and_inches() {
        assert_eq!(CutUnits::Millimeters.format_speed(100.0), "100 mm/s");
        assert_eq!(CutUnits::Inches.format_speed(100.0), "3.9 in/s");
        assert_eq!(CutUnits::Inches.format_speed(254.0), "10 in/s");
    }

    #[test]
    fn typed_values_accept_either_suffix() {
        let mm = CutUnits::Millimeters;
        let inches = CutUnits::Inches;
        assert!((mm.parse_length("25.4 mm").expect("millimetre value") - 25.4).abs() < 1.0e-3);
        assert!((mm.parse_length("1 in").expect("inch value") - 25.4).abs() < 1.0e-3);
        assert!((inches.parse_length("2").expect("selected inches") - 50.8).abs() < 1.0e-3);
        assert!((mm.parse_length("2").expect("selected millimetres") - 2.0).abs() < 1.0e-3);
        assert_eq!(mm.parse_length("-1"), None);
        assert_eq!(mm.parse_length("wide"), None);
        assert_eq!(mm.parse_length("1 in"), Some(25.4));
    }
}
