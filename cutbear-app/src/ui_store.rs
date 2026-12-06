//! The standalone app's saved look: palette and interface scale.
//!
//! Kept in the per-user config directory, beside nothing else that CutBear
//! writes. A write goes to a temporary file, is synced, then renamed, so a
//! crash mid-save leaves the previous settings readable.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::app::UiSettings;

const UI_FILE: &str = "ui.json";
const UI_TEMP_FILE: &str = "ui.json.tmp";

/// On-disk location for the app's look.
#[derive(Clone, Debug)]
pub(crate) struct UiStore {
    root: Option<PathBuf>,
}

impl UiStore {
    /// The per-user config directory, honouring `XDG_CONFIG_HOME`.
    pub(crate) fn system() -> Self {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .map(|home| home.join(".config"))
            })
            .unwrap_or_else(std::env::temp_dir);
        Self {
            root: Some(config.join("cutbear")),
        }
    }

    /// A store that never reads or writes, so a test never depends on the
    /// user's own settings.
    #[cfg(test)]
    pub(crate) fn disabled() -> Self {
        Self { root: None }
    }

    /// Reads the saved look. A missing or unreadable file means the defaults,
    /// because a bad settings file must never stop the app opening.
    pub(crate) fn load(&self) -> UiSettings {
        let Some(path) = self.path() else {
            return UiSettings::default();
        };
        match fs::read_to_string(path) {
            Ok(source) => serde_json::from_str(&source).unwrap_or_default(),
            Err(_) => UiSettings::default(),
        }
    }

    /// Writes the look, replacing the previous file atomically.
    pub(crate) fn save(&self, settings: &UiSettings) -> Result<(), String> {
        let Some(path) = self.path() else {
            return Ok(());
        };
        if let Some(directory) = path.parent()
            && let Err(error) = fs::create_dir_all(directory)
        {
            return Err(format!("could not create the settings directory: {error}"));
        }
        let source = serde_json::to_string_pretty(settings)
            .map_err(|error| format!("could not encode the settings: {error}"))?;
        let temp = path.with_file_name(UI_TEMP_FILE);
        write_synced(&temp, source.as_bytes())
            .and_then(|()| fs::rename(&temp, &path))
            .map_err(|error| {
                let _ = fs::remove_file(&temp);
                format!("could not save the settings: {error}")
            })
    }

    fn path(&self) -> Option<PathBuf> {
        self.root.as_ref().map(|root| root.join(UI_FILE))
    }
}

/// Writes and flushes, so a rename cannot publish a half-written file.
fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cutbear_ui::{CutJobPreset, PaletteId};

    fn temp_root(label: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("cutbear-ui-store-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        root
    }

    #[test]
    fn a_saved_look_comes_back_on_the_next_launch() {
        let root = temp_root("round-trip");
        let store = UiStore {
            root: Some(root.clone()),
        };
        let settings = UiSettings {
            palette: PaletteId::Light,
            scale: 1.25,
            units: cutbear_ui::CutUnits::Inches,
            vinyl: Some(cutbear_core::VinylStock::pin_feed(381.0, 12.7)),
            saved_vinyl: vec![cutbear_core::SavedVinyl {
                name: "Shop pin".to_string(),
                stock: cutbear_core::VinylStock::pin_feed(381.0, 12.7),
            }],
            saved_jobs: vec![CutJobPreset {
                name: "Six across".to_string(),
                profile_id: "cm-24".to_string(),
                layout: Default::default(),
                settings: cutbear_core::CutterSettings::new(300, 300),
                vinyl_width_mm: 609.6,
                vinyl_length_mm: 3_000.0,
                lock_cut_ratio: true,
                fit_cut_area_to_job: true,
                production: Default::default(),
                material_id: String::new(),
            }],
        };
        store.save(&settings).expect("save");
        assert_eq!(store.load(), settings);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_missing_or_broken_file_falls_back_to_the_defaults() {
        let root = temp_root("broken");
        let store = UiStore {
            root: Some(root.clone()),
        };
        assert_eq!(store.load(), UiSettings::default());
        fs::create_dir_all(&root).expect("create root");
        fs::write(root.join(UI_FILE), "{ not json").expect("write broken file");
        assert_eq!(store.load(), UiSettings::default());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_disabled_store_never_touches_the_disk() {
        let store = UiStore::disabled();
        assert_eq!(store.load(), UiSettings::default());
        assert!(store.save(&UiSettings::default()).is_ok());
    }
}
