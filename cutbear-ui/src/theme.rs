//! CutBear panel colors, shared by the ImageBear dock and the standalone app.
//!
//! The colours live in one `Palette` so the standalone app can offer a choice
//! of looks and repaint every surface at once. Panels ask for a colour by role
//! (`text()`, `muted()`, `accent()`) rather than naming a constant.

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

/// The palette lives in the egui context, so two contexts in one process — a
/// dock and the standalone window, or two tests running side by side — cannot
/// see each other's look.
fn palette_id() -> egui::Id {
    egui::Id::unique("cutbear.theme.palette")
}

/// The palette this context draws with.
pub fn palette(ctx: &egui::Context) -> Palette {
    ctx.data(|data| data.get_temp::<Palette>(palette_id()))
        .unwrap_or(DARK)
}

/// Switches the look for one context. The caller repaints, so the next frame
/// uses it.
pub fn set(ctx: &egui::Context, next: Palette) {
    ctx.data_mut(|data| data.insert_temp(palette_id(), next));
}

/// Anything a colour can be read from: a context, or a panel that knows its
/// own context.
pub trait InContext {
    /// The egui context this is drawn in.
    fn egui_context(&self) -> &egui::Context;
}

impl InContext for egui::Context {
    fn egui_context(&self) -> &egui::Context {
        self
    }
}

impl InContext for egui::Ui {
    fn egui_context(&self) -> &egui::Context {
        self.ctx()
    }
}

/// The palette of whatever is drawing.
pub fn look(source: &impl InContext) -> Palette {
    palette(source.egui_context())
}

/// Primary text.
pub fn text(source: &impl InContext) -> Color32 {
    look(source).text
}

/// Secondary text, hints, and units.
pub fn muted(source: &impl InContext) -> Color32 {
    look(source).muted
}

/// Panel borders and separators.
pub fn border(source: &impl InContext) -> Color32 {
    look(source).border
}

/// Window bars, panels and dialogs.
pub fn bar_bg(source: &impl InContext) -> Color32 {
    look(source).bar_bg
}

/// The artwork canvas behind the sheet.
pub fn canvas_bg(source: &impl InContext) -> Color32 {
    look(source).canvas_bg
}

/// Text field and well backgrounds.
pub fn well_bg(source: &impl InContext) -> Color32 {
    look(source).well_bg
}

/// The CutBear orange used for the title, marks and selections.
pub fn accent(source: &impl InContext) -> Color32 {
    look(source).accent
}

/// Points egui's own widgets at the palette, so buttons, pickers, windows and
/// scroll bars match the panels they sit in.
pub fn apply(ctx: &egui::Context) {
    let palette = palette(ctx);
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
    fn each_context_keeps_its_own_palette() {
        let first = egui::Context::default();
        let second = egui::Context::default();
        assert_eq!(
            palette(&first),
            DARK,
            "a fresh context opens on the default"
        );

        set(&first, PaletteId::Light.palette());
        assert_eq!(text(&first), PaletteId::Light.palette().text);
        assert!(!palette(&first).dark);
        assert_eq!(
            palette(&second),
            DARK,
            "a palette change must not leak into another context"
        );
    }
}
