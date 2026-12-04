//! Starting material presets for common sign-shop media.
//!
//! These are conservative starting values, not validated recipes. Every
//! machine, blade holder, and batch of media needs a scrap test before a
//! production run.

use editor_plotter::CutterSettings;

use crate::production::ProductionSettings;

/// One material recipe. Values are starting points and must be verified on
/// scrap before production.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaterialPreset {
    /// Stable identifier used in saved jobs and preferences.
    pub id: &'static str,
    /// Operator-visible name.
    pub name: &'static str,
    /// Starting downforce in grams-force.
    pub force_gf: u16,
    /// Starting speed in millimetres per second.
    pub speed_mm_s: u16,
    /// Number of passes.
    pub passes: u8,
    /// Blade pivot offset in millimetres.
    pub blade_offset_mm: f32,
    /// Overcut past the start point in millimetres.
    pub overcut_mm: f32,
    /// Whether the preset mirrors the design for the media's back side.
    pub mirror_horizontal: bool,
    /// Short operator note.
    pub note: &'static str,
}

impl MaterialPreset {
    /// Force and speed for this material.
    pub fn settings(self) -> CutterSettings {
        CutterSettings::new(self.force_gf, self.speed_mm_s)
    }

    /// Production values for this material, leaving weeding and cleanup at
    /// their defaults.
    pub fn production(self) -> ProductionSettings {
        ProductionSettings {
            passes: self.passes,
            blade_offset_mm: self.blade_offset_mm,
            overcut_mm: self.overcut_mm,
            ..ProductionSettings::default()
        }
    }
}

/// Built-in material recipes.
pub const MATERIAL_PRESETS: &[MaterialPreset] = &[
    MaterialPreset {
        id: "cast-vinyl",
        name: "Cast vinyl",
        force_gf: 80,
        speed_mm_s: 100,
        passes: 1,
        blade_offset_mm: 0.25,
        overcut_mm: 0.4,
        mirror_horizontal: false,
        note: "General cast sign vinyl. Start light and test a corner.",
    },
    MaterialPreset {
        id: "calendered-vinyl",
        name: "Calendered vinyl (Oracal 651 class)",
        force_gf: 100,
        speed_mm_s: 80,
        passes: 1,
        blade_offset_mm: 0.3,
        overcut_mm: 0.5,
        mirror_horizontal: false,
        note: "Thicker calendered film. Check blade depth before a long run.",
    },
    MaterialPreset {
        id: "htv",
        name: "Heat-transfer vinyl",
        force_gf: 120,
        speed_mm_s: 50,
        passes: 2,
        blade_offset_mm: 0.25,
        overcut_mm: 1.0,
        mirror_horizontal: true,
        note: "Mirror the design and cut the back of the carrier.",
    },
    MaterialPreset {
        id: "reflective",
        name: "Reflective sheeting",
        force_gf: 160,
        speed_mm_s: 30,
        passes: 2,
        blade_offset_mm: 0.35,
        overcut_mm: 1.5,
        mirror_horizontal: false,
        note: "Heavy reflective film. Multiple slow passes reduce tearing.",
    },
    MaterialPreset {
        id: "mask-film",
        name: "Mask film",
        force_gf: 60,
        speed_mm_s: 150,
        passes: 1,
        blade_offset_mm: 0.2,
        overcut_mm: 0.3,
        mirror_horizontal: false,
        note: "Thin application tape. Use a sharp blade and light force.",
    },
];

/// Looks up a material preset by its stable id.
pub fn material(id: &str) -> Option<&'static MaterialPreset> {
    MATERIAL_PRESETS.iter().find(|preset| preset.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_has_a_unique_id_and_usable_values() {
        let mut ids = std::collections::HashSet::new();
        for preset in MATERIAL_PRESETS {
            assert!(ids.insert(preset.id), "duplicate material id {}", preset.id);
            assert!(preset.force_gf > 0);
            assert!(preset.speed_mm_s >= 10);
            assert!((1..=10).contains(&preset.passes));
            assert!(preset.blade_offset_mm >= 0.0);
            assert!(preset.overcut_mm >= 0.0);
        }
    }

    #[test]
    fn htv_mirrors_and_uses_two_passes() {
        let htv = material("htv").expect("htv preset");
        assert!(htv.mirror_horizontal);
        assert_eq!(htv.passes, 2);
        assert_eq!(htv.settings().force_gf, 120);
    }
}
