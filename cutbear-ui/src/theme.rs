//! CutBear panel colors, shared by the ImageBear dock and the standalone app.
//!
//! The colours live in one `Palette` so the standalone app can offer a choice
//! of looks and repaint every surface at once. Panels ask for a colour by role
//! (`text()`, `muted()`, `accent()`) rather than naming a constant.

use std::sync::RwLock;

use egui::{Color32, Stroke};
use serde::{Deserialize, Serialize};

/// Every colour the CutBear chrome draws with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// Window bars, panels and dialogs.
    pub bar_bg: Color32,
    /// The artwork canvas behind the sheet.
    pub canvas_bg: Color32,
    /// Panel borders and separators.
    pub border: Color32,
    /// Primary text.
    pub text: Color32,
    /// Secondary text, hints, and units.
    pub muted: Color32,
    /// Text field and well backgrounds.
    pub well_bg: Color32,
    /// The CutBear orange used for the title, marks and selections.
    pub accent: Color32,
    /// Whether egui's dark widget set is the right base for this palette.
    pub dark: bool,
}

/// The look CutBear shipped with before palettes existed.
pub const DARK: Palette = Palette {
    bar_bg: Color32::from_rgb(56, 56, 56),
    canvas_bg: Color32::from_rgb(40, 40, 40),
    border: Color32::from_rgb(80, 80, 80),
    text: Color32::from_rgb(225, 225, 225),
    muted: Color32::from_rgb(160, 160, 160),
    well_bg: Color32::from_rgb(44, 44, 44),
    accent: Color32::from_rgb(232, 146, 74),
    dark: true,
};

/// Dark chrome with a cooler, dimmer canvas for long sessions in a dim shop.
pub const MIDNIGHT: Palette = Palette {
    bar_bg: Color32::from_rgb(30, 34, 42),
    canvas_bg: Color32::from_rgb(22, 25, 31),
    border: Color32::from_rgb(62, 70, 82),
    text: Color32::from_rgb(218, 226, 238),
    muted: Color32::from_rgb(148, 160, 176),
    well_bg: Color32::from_rgb(36, 42, 52),
    accent: Color32::from_rgb(116, 178, 214),
    dark: true,
};

/// Light chrome for a bright desk or a projector.
pub const LIGHT: Palette = Palette {
    bar_bg: Color32::from_rgb(236, 236, 234),
    canvas_bg: Color32::from_rgb(247, 247, 245),
    border: Color32::from_rgb(198, 198, 196),
    text: Color32::from_rgb(32, 32, 36),
    muted: Color32::from_rgb(96, 96, 104),
    well_bg: Color32::from_rgb(222, 222, 220),
    accent: Color32::from_rgb(196, 106, 34),
    dark: false,
};

/// The palettes the settings offer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaletteId {
    /// Dark chrome, neutral grey.
    #[default]
    Dark,
    /// Dark chrome, cool blue.
    Midnight,
    /// Light chrome for a bright room.
    Light,
}

impl PaletteId {
    /// Every choice, in menu order.
    pub const ALL: [Self; 3] = [Self::Dark, Self::Midnight, Self::Light];

    /// The name shown in the settings.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Midnight => "Midnight",
            Self::Light => "Light",
        }
    }

    /// The colours this choice draws with.
    pub const fn palette(self) -> Palette {
        match self {
            Self::Dark => DARK,
            Self::Midnight => MIDNIGHT,
            Self::Light => LIGHT,
        }
    }
}

static ACTIVE: RwLock<Palette> = RwLock::new(DARK);

/// The palette every panel and the app chrome currently draw with.
pub fn palette() -> Palette {
    *ACTIVE.read().unwrap_or_else(|error| error.into_inner())
}

/// Switches the look. The caller repaints, so the next frame uses it.
pub fn set_palette(next: Palette) {
    *ACTIVE.write().unwrap_or_else(|error| error.into_inner()) = next;
}

/// Primary text.
pub fn text() -> Color32 {
    palette().text
}

/// Secondary text, hints, and units.
pub fn muted() -> Color32 {
    palette().muted
}

/// Panel borders and separators.
pub fn border() -> Color32 {
    palette().border
}

/// Window bars, panels and dialogs.
pub fn bar_bg() -> Color32 {
    palette().bar_bg
}

/// The artwork canvas behind the sheet.
pub fn canvas_bg() -> Color32 {
    palette().canvas_bg
}

/// Text field and well backgrounds.
pub fn well_bg() -> Color32 {
    palette().well_bg
}

/// The CutBear orange used for the title, marks and selections.
pub fn accent() -> Color32 {
    palette().accent
}

/// Points egui's own widgets at the palette, so buttons, pickers, windows and
/// scroll bars match the panels they sit in.
pub fn apply(ctx: &egui::Context) {
    let palette = palette();
    let mut visuals = if palette.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.panel_fill = palette.bar_bg;
    visuals.window_fill = palette.bar_bg;
    visuals.faint_bg_color = palette.well_bg;
    visuals.extreme_bg_color = palette.well_bg;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.border);
    visuals.selection.bg_fill = palette.accent.gamma_multiply(0.45);
    visuals.selection.stroke = Stroke::new(1.0, palette.text);
    visuals.hyperlink_color = palette.accent;
    ctx.set_visuals(visuals);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_palette_keeps_text_readable_on_its_own_background() {
        fn luminance(color: Color32) -> f32 {
            fn channel(value: u8) -> f32 {
                let value = f32::from(value) / 255.0;
                if value <= 0.039_28 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            }
            0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
        }

        fn contrast(a: Color32, b: Color32) -> f32 {
            let (a, b) = (luminance(a), luminance(b));
            let (bright, dark) = if a > b { (a, b) } else { (b, a) };
            (bright + 0.05) / (dark + 0.05)
        }

        for id in PaletteId::ALL {
            let palette = id.palette();
            for (background, name) in [(palette.bar_bg, "bar"), (palette.canvas_bg, "canvas")] {
                assert!(
                    contrast(palette.text, background) >= 4.5,
                    "{} text on the {name} is below 4.5:1",
                    id.label()
                );
                assert!(
                    contrast(palette.muted, background) >= 3.0,
                    "{} muted text on the {name} is below 3:1",
                    id.label()
                );
            }
        }
    }

    #[test]
    fn the_active_palette_can_be_switched_and_read_back() {
        let original = palette();
        set_palette(PaletteId::Light.palette());
        assert_eq!(text(), PaletteId::Light.palette().text);
        assert!(!palette().dark);
        set_palette(original);
        assert_eq!(palette(), original);
    }
}
