//! Cutter profiles and per-job tool settings.
//!
//! Flexi 22 lists these models as supported, but no public CSM file was
//! available for inspection, so the built-in limits follow the Roland manuals.
//!
//! References:
//! - Roland CAMM-1 CM-12/CM-24 User's Manual R3:
//!   <https://downloadcenter.rolanddg.com/contents/manuals/CM-24+12_USE_E_R3.pdf>
//! - Roland GX-24 User's Manual R5:
//!   <https://downloadcenter.rolanddg.com/contents/manuals/GX-24_USE_EN_R5.pdf>
//! - SAi Flexi 22 cutter compatibility list:
//!   <https://support.thinksai.com/hc/en-us/articles/4411556318356-Cutter-Compatibility-List-Flexi-22>

use std::ops::{Deref, DerefMut};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::protocols::Protocol;
use crate::serial::{CM24_SERIAL_CONFIG, SerialConfig};
use crate::status::{CAMM1_STATUS_QUERY, CutterStatusQuery};
use crate::transport::{
    CAMM_GL3_ABORT_COMMAND, CAMM_GL3_BLADE_OFFSET_OFF_COMMAND, CAMM_GL3_MOTOR_HOLD_COMMAND,
    CAMM_GL3_MOTOR_RELEASE_COMMAND,
};

/// Cutting limits shared by built-in and custom machines.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CutterLimits {
    /// Plotter units per millimetre.
    pub units_per_mm: u32,
    /// Maximum cutting width in millimetres. This is the machine's cutting
    /// area, not its wider loadable-media width.
    pub max_media_width_mm: f32,
    /// Maximum cutting length in millimetres. This is the machine's cutting
    /// area; roll media length itself is not restricted.
    pub max_media_length_mm: f32,
    /// Minimum cutting force in grams-force.
    pub min_force_gf: u16,
    /// Maximum cutting force in grams-force.
    pub max_force_gf: u16,
    /// Maximum cutting speed in millimetres per second.
    pub max_speed_mm_s: u16,
    /// Conservative initial force for a new job.
    pub default_force_gf: u16,
    /// Conservative initial speed for a new job.
    pub default_speed_mm_s: u16,
    /// Tool stations the cutter can select with `SP`.
    #[serde(default = "default_tool_stations")]
    pub tool_stations: u8,
}

/// Tool stations used by a profile when none was saved.
pub const fn default_tool_stations() -> u8 {
    1
}

impl Default for CutterLimits {
    fn default() -> Self {
        CAMM1_CM24.limits
    }
}

/// Which tool instructions a profile's firmware understands.
///
/// The Roland PNC-900 manual is the primary source: its CAMM-GL III mode1 and
/// mode2 instruction list gives `!ST n`, n = 0 or 1, as "Select Tool", and the
/// same manual has no force instruction at all, because the blade force is a
/// front-panel slider. The CAMM-1 CM and GX series instead accept the HP-GL
/// `SP` and `!FS` extensions, and their profiles keep sending those.
///
/// A third-party CM-24 guide under `info/` calls `!ST` a sheet-type
/// (roll/piece) command instead. Both readings cannot be right, and no Roland
/// CAM-24 manual or capture here settles it, so `Station` is used only where a
/// machine's own manual backs it: the PNC-900 profile below, and machine files
/// whose author asks for it explicitly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolCommands {
    /// HP-GL `SP` selects the station and `!FS` sets the cutting force.
    #[default]
    SpAndForce,
    /// CAMM-GL III `!ST` selects the station, and the force stays on the
    /// machine's own control.
    ///
    /// Source: Roland PNC-900 User's Manual, section 8 (mode1 and mode2
    /// instructions: `!ST n [terminator]`, n [0, 1], "Select Tool") and
    /// section 11 (the force is a panel slider). The PNC-900 numbers its one
    /// tool from zero, so a job on station 1 sends `!ST0`.
    Station,
}

impl ToolCommands {
    /// Stable key used by machine profile files.
    pub const fn key(self) -> &'static str {
        match self {
            Self::SpAndForce => "sp-and-force",
            Self::Station => "camm-gl3",
        }
    }

    /// Parses a machine profile's `tool_commands` value.
    ///
    /// Only the two documented keys are accepted, case-insensitively. Extra
    /// spellings would be guesses a profile author has no way to discover.
    pub fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "sp-and-force" => Some(Self::SpAndForce),
            "camm-gl3" => Some(Self::Station),
            _ => None,
        }
    }

    /// Whether the force travels on the wire.
    pub const fn sends_force(self) -> bool {
        matches!(self, Self::SpAndForce)
    }

    /// Whether the profile speaks CAMM-GL III, whose handshake instructions
    /// document the `ESC.B` remaining-buffer query.
    pub const fn queries_buffer(self) -> bool {
        matches!(self, Self::Station)
    }

    /// The firmware abort this command set documents, if any.
    ///
    /// `ESC.K` comes from the PNC-900 manual's device-control list: it aborts
    /// the CAMM-GL III instruction in progress and clears the data buffer. The
    /// CAMM-1 `SP`/`!FS` profiles have no abort in the material here, so they
    /// keep the best-effort pen-up alone.
    pub const fn abort_command(self) -> Option<&'static [u8]> {
        match self {
            Self::SpAndForce => None,
            Self::Station => Some(CAMM_GL3_ABORT_COMMAND),
        }
    }
}

/// Who applies the drag-knife blade offset.
///
/// A machine file asks with `blade_offset = host`; the default keeps the
/// cutter's own compensation and sends nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BladeOffset {
    /// The cutter compensates for its own blade. No command is sent.
    #[default]
    Firmware,
    /// The host compensates the path, so a job sends `!ZO 0` to turn the
    /// firmware's compensation off.
    ///
    /// Only a third-party CM-24 guide documents `!ZO`; the PNC-900 manual has
    /// no such instruction and the CAMM-GL II manual names no offset command
    /// at all. The opt-in is what keeps an undocumented command off every
    /// machine whose author did not ask for it.
    Host,
}

impl BladeOffset {
    /// Stable key used by machine profile files.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Firmware => "firmware",
            Self::Host => "host",
        }
    }

    /// Parses a machine profile's `blade_offset` value.
    pub fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "firmware" => Some(Self::Firmware),
            "host" => Some(Self::Host),
            _ => None,
        }
    }
}

/// A cutter's command, connection, and physical limits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CutterProfile {
    /// Stable identifier used when settings are persisted.
    pub id: &'static str,
    /// Human-readable profile name.
    pub display_name: &'static str,
    /// Physical and tool limits.
    pub limits: CutterLimits,
    /// Serial connection settings for this machine.
    pub serial: SerialConfig,
    /// Command dialect this machine accepts.
    pub protocol: Protocol,
    /// Whether the profile selects tools with `SP` and sets force with `!FS`,
    /// or uses CAMM-GL III `!ST` and leaves force on the machine.
    pub tool_commands: ToolCommands,
    /// Who compensates the blade offset. `Host` sends `!ZO 0`; the default
    /// sends nothing and leaves the compensation to the cutter.
    pub blade_offset: BladeOffset,
    /// Whether a job energises the motors with `!MC` first and releases them
    /// with `!MC 0` when it ends.
    ///
    /// Off by default, because the instruction's effect depends on the model:
    /// the CAMM-GL II manual calls it spindle motor control, where `!MC`
    /// leaves the motor on and `!MC 0` keeps it off, while a third-party CM-24
    /// guide reads `!MC 1` as holding the servo motors. A machine profile asks
    /// for it with `motor_hold = on` only when that model wants it.
    pub motor_hold: bool,
    /// Optional setup step the operator must perform on the cutter.
    pub setup_note: &'static str,
    /// Documented live status command, when the profile has one.
    pub status_query: Option<CutterStatusQuery>,
}

impl Deref for CutterProfile {
    type Target = CutterLimits;

    fn deref(&self) -> &Self::Target {
        &self.limits
    }
}

impl CutterProfile {
    /// Returns the default tool settings for this profile.
    pub fn default_settings(self) -> CutterSettings {
        CutterSettings {
            force_gf: self.limits.default_force_gf,
            speed_mm_s: self.limits.default_speed_mm_s,
        }
    }

    /// Whether a job on this profile puts cutting force on the wire.
    ///
    /// A dialect may not carry force at all, and a CAMM-GL III machine sets it
    /// on its own control, so both have to agree before the force control
    /// reaches the cutter.
    pub const fn sends_force(self) -> bool {
        self.protocol.sends_force() && self.tool_commands.sends_force()
    }

    /// Whether a long job on this profile waits for documented buffer space.
    ///
    /// The `ESC.B` query and the `ESC.K` abort are CAMM-GL III device
    /// controls, so they belong to the HP-GL stream this build emits for a
    /// `Station` profile. A machine file that pairs `tool_commands =
    /// camm-gl3` with another dialect sends neither, because that stream is
    /// not CAMM-GL III.
    pub const fn queries_buffer(self) -> bool {
        matches!(self.protocol, Protocol::Hpgl) && self.tool_commands.queries_buffer()
    }

    /// The device-control instruction that stops a cancelled job on this
    /// machine, when its manual documents one.
    pub const fn abort_command(self) -> Option<&'static [u8]> {
        match self.protocol {
            Protocol::Hpgl => self.tool_commands.abort_command(),
            Protocol::Gpgl | Protocol::Dmpl => None,
        }
    }

    /// The command that turns the cutter's own blade-offset compensation off,
    /// when the profile asked for it.
    ///
    /// `!ZO` is a CAMM-GL III instruction, so it only rides an HP-GL stream,
    /// and only for a profile whose machine file says `blade_offset = host`.
    pub const fn blade_offset_command(self) -> Option<&'static [u8]> {
        if matches!(self.protocol, Protocol::Hpgl) && matches!(self.blade_offset, BladeOffset::Host)
        {
            Some(CAMM_GL3_BLADE_OFFSET_OFF_COMMAND)
        } else {
            None
        }
    }

    /// The motor-hold command this profile's jobs start with, when enabled.
    ///
    /// Only a profile that asked for `motor_hold` sends one, and only on the
    /// CAMM-GL III dialect whose manual documents `!MC`.
    pub const fn motor_hold_command(self) -> Option<&'static [u8]> {
        if self.motor_hold && matches!(self.protocol, Protocol::Hpgl) {
            Some(CAMM_GL3_MOTOR_HOLD_COMMAND)
        } else {
            None
        }
    }

    /// The motor-release command written after the last path of a held job.
    pub const fn motor_release_command(self) -> Option<&'static [u8]> {
        if self.motor_hold && matches!(self.protocol, Protocol::Hpgl) {
            Some(CAMM_GL3_MOTOR_RELEASE_COMMAND)
        } else {
            None
        }
    }
}

/// Settings that apply to one job, separate from the job's geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutterSettings {
    /// Cutting force in grams-force.
    pub force_gf: u16,
    /// Cutting speed in millimetres per second.
    pub speed_mm_s: u16,
}

impl CutterSettings {
    /// Creates a force and speed pair. Limits are checked when encoding.
    pub const fn new(force_gf: u16, speed_mm_s: u16) -> Self {
        Self {
            force_gf,
            speed_mm_s,
        }
    }

    /// Rounds the speed down to the whole centimetres per second the encoder
    /// writes and clamps it to `10..=max_speed_mm_s`.
    pub fn normalize_speed(&mut self, max_speed_mm_s: u16) {
        let max = max_speed_mm_s.max(10);
        let speed = self.speed_mm_s.clamp(10, max);
        self.speed_mm_s = (speed / 10 * 10).max(10).min(max);
    }
}

/// Stable id for the user-configured cutter in the machine menu.
pub const CUSTOM_CUTTER_ID: &str = "custom-cutter";

const CUSTOM_CUTTER_DISPLAY_NAME: &str = "Custom cutter";
const CUSTOM_CUTTER_SETUP_NOTE: &str =
    "Uses the selected command dialect. Verify that the machine accepts it before cutting.";

/// Editable machine settings for a cutter that accepts the current CAMM-GL output.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomCutter {
    /// Physical and tool limits.
    #[serde(flatten)]
    pub limits: CutterLimits,
    /// Serial connection settings for this machine.
    pub serial: SerialConfig,
    /// Command dialect this machine accepts. A saved setting without the key
    /// keeps the HP-GL output this build sent before the field existed.
    #[serde(default, deserialize_with = "deserialize_protocol_lenient")]
    pub protocol: Protocol,
    /// Tool instructions this machine accepts. A saved setting without the key
    /// keeps the `SP` and `!FS` output this build sent before the field
    /// existed.
    #[serde(default)]
    pub tool_commands: ToolCommands,
    /// Whether jobs hold the motors with `!MC` until they end. A saved setting
    /// without the key keeps the previous output, which held nothing.
    #[serde(default)]
    pub motor_hold: bool,
    /// Who compensates the blade offset. A saved setting without the key keeps
    /// the firmware's own compensation, which is what this build sent before.
    #[serde(default)]
    pub blade_offset: BladeOffset,
}

impl Default for CustomCutter {
    fn default() -> Self {
        Self {
            limits: CutterLimits::default(),
            serial: CM24_SERIAL_CONFIG,
            protocol: Protocol::Hpgl,
            tool_commands: ToolCommands::SpAndForce,
            motor_hold: false,
            blade_offset: BladeOffset::Firmware,
        }
    }
}

impl Deref for CustomCutter {
    type Target = CutterLimits;

    fn deref(&self) -> &Self::Target {
        &self.limits
    }
}

impl DerefMut for CustomCutter {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.limits
    }
}

impl CustomCutter {
    /// Bounds accepted by the custom cutter controls and settings file.
    pub const MIN_MEDIA_MM: f32 = 1.0;
    pub const MAX_MEDIA_MM: f32 = 100_000.0;
    pub const MIN_UNITS_PER_MM: u32 = 1;
    pub const MAX_UNITS_PER_MM: u32 = 2_540;
    pub const MIN_FORCE_GF: u16 = 1;
    pub const MAX_FORCE_GF: u16 = 1_000;
    pub const MIN_SPEED_MM_S: u16 = 10;
    pub const MAX_SPEED_MM_S: u16 = 2_000;
    pub const MIN_TOOL_STATIONS: u8 = 1;
    pub const MAX_TOOL_STATIONS: u8 = 8;
    pub const MIN_BAUD_RATE: u32 = 300;
    pub const MAX_BAUD_RATE: u32 = 1_000_000;

    /// Clamps every field to values the encoder and serial transport can use.
    pub fn sanitize(&mut self) {
        self.max_media_width_mm = finite_dimension(self.max_media_width_mm, 584.0);
        self.max_media_length_mm = finite_dimension(self.max_media_length_mm, 24_998.0);
        self.units_per_mm = self
            .units_per_mm
            .clamp(Self::MIN_UNITS_PER_MM, Self::MAX_UNITS_PER_MM);

        self.min_force_gf = self
            .min_force_gf
            .clamp(Self::MIN_FORCE_GF, Self::MAX_FORCE_GF);
        self.max_force_gf = self
            .max_force_gf
            .clamp(Self::MIN_FORCE_GF, Self::MAX_FORCE_GF);
        if self.min_force_gf > self.max_force_gf {
            // Max force is the machine ceiling. Lower the minimum instead of
            // swapping the fields, so a bad saved value cannot invert them.
            self.min_force_gf = self.max_force_gf;
        }
        self.default_force_gf = self
            .default_force_gf
            .clamp(self.min_force_gf, self.max_force_gf);

        // The encoder writes whole centimetres per second, so both the limit
        // and the default must be multiples of 10 mm/s.
        self.max_speed_mm_s = self
            .max_speed_mm_s
            .clamp(Self::MIN_SPEED_MM_S, Self::MAX_SPEED_MM_S);
        self.max_speed_mm_s -= self.max_speed_mm_s % 10;
        self.default_speed_mm_s = self
            .default_speed_mm_s
            .clamp(Self::MIN_SPEED_MM_S, self.max_speed_mm_s);
        self.default_speed_mm_s -= self.default_speed_mm_s % 10;
        self.tool_stations = self
            .tool_stations
            .clamp(Self::MIN_TOOL_STATIONS, Self::MAX_TOOL_STATIONS);
        if self.protocol != Protocol::Hpgl {
            self.tool_stations = 1;
        }

        self.serial.baud_rate = self
            .serial
            .baud_rate
            .clamp(Self::MIN_BAUD_RATE, Self::MAX_BAUD_RATE);
        self.serial.stop_bits = if self.serial.stop_bits == 2 { 2 } else { 1 };
        self.serial.write_timeout = self
            .serial
            .write_timeout
            .clamp(Duration::from_millis(100), Duration::from_secs(30));
    }

    /// Builds the effective CAMM-GL profile used by the preview and encoder.
    pub fn profile(&self) -> CutterProfile {
        let mut custom = *self;
        custom.sanitize();
        CutterProfile {
            id: CUSTOM_CUTTER_ID,
            display_name: CUSTOM_CUTTER_DISPLAY_NAME,
            limits: custom.limits,
            serial: custom.serial,
            protocol: custom.protocol,
            tool_commands: custom.tool_commands,
            blade_offset: custom.blade_offset,
            motor_hold: custom.motor_hold,
            setup_note: CUSTOM_CUTTER_SETUP_NOTE,
            status_query: None,
        }
    }
}

/// Reads a protocol key and keeps the previous HP-GL behavior when a saved
/// setting carries a value this build does not know. Failing the whole struct
/// would discard the machine's limits, serial settings, and force and speed.
fn deserialize_protocol_lenient<'de, D>(deserializer: D) -> Result<Protocol, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Protocol::deserialize(deserializer).unwrap_or_default())
}

fn finite_dimension(value: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(CustomCutter::MIN_MEDIA_MM, CustomCutter::MAX_MEDIA_MM)
    } else {
        fallback
    }
}

/// Roland CAMM-1 CM-12 profile.
///
/// Source: Roland CAMM-1 CM-12/CM-24 User's Manual R3, sections 3-2 and 9.
/// The 280 mm maximum cutting area is narrower than the 50-406 mm loadable
/// media width. DIP switch SW-8 ON (heavy media) limits speed to 100 mm/s.
pub const CAMM1_CM12: CutterProfile = CutterProfile {
    id: "roland-camm1-cm12",
    display_name: "Roland CAMM-1 CM-12",
    limits: CutterLimits {
        units_per_mm: 40,
        max_media_width_mm: 280.0,
        max_media_length_mm: 24_998.0,
        min_force_gf: 30,
        max_force_gf: 200,
        max_speed_mm_s: 400,
        default_force_gf: 80,
        default_speed_mm_s: 100,
        tool_stations: 1,
    },
    serial: CM24_SERIAL_CONFIG,
    protocol: Protocol::Hpgl,
    tool_commands: ToolCommands::SpAndForce,
    blade_offset: BladeOffset::Firmware,
    motor_hold: false,
    setup_note: "",
    status_query: Some(CAMM1_STATUS_QUERY),
};

/// Roland CAMM-1 CM-24 profile.
///
/// Source: Roland CAMM-1 CM-12/CM-24 User's Manual R3, sections 3-2 and 9.
/// The 584 mm maximum cutting area is narrower than the 50-711 mm loadable
/// media width. DIP switch SW-8 ON (heavy media) limits speed to 100 mm/s.
pub const CAMM1_CM24: CutterProfile = CutterProfile {
    id: "roland-camm1-cm24",
    display_name: "Roland CAMM-1 CM-24",
    limits: CutterLimits {
        units_per_mm: 40,
        max_media_width_mm: 584.0,
        max_media_length_mm: 24_998.0,
        min_force_gf: 30,
        max_force_gf: 200,
        max_speed_mm_s: 400,
        default_force_gf: 80,
        default_speed_mm_s: 100,
        tool_stations: 1,
    },
    serial: CM24_SERIAL_CONFIG,
    protocol: Protocol::Hpgl,
    tool_commands: ToolCommands::SpAndForce,
    blade_offset: BladeOffset::Firmware,
    motor_hold: false,
    setup_note: "",
    status_query: Some(CAMM1_STATUS_QUERY),
};

/// Roland CAMM-1 Servo GX-24 profile.
///
/// Source: Roland GX-24 User's Manual R5, section 7-3, and the GX-24 Reference
/// Guide. The 584 mm maximum cutting area is narrower than the 50-700 mm
/// loadable media width. The !FS CMD soft-mode setting must be ON for software
/// force control.
pub const CAMM1_GX24: CutterProfile = CutterProfile {
    id: "roland-camm1-gx24",
    display_name: "Roland CAMM-1 Servo GX-24",
    limits: CutterLimits {
        units_per_mm: 40,
        max_media_width_mm: 584.0,
        max_media_length_mm: 24_998.0,
        min_force_gf: 30,
        max_force_gf: 250,
        max_speed_mm_s: 500,
        default_force_gf: 80,
        default_speed_mm_s: 100,
        tool_stations: 1,
    },
    serial: CM24_SERIAL_CONFIG,
    protocol: Protocol::Hpgl,
    tool_commands: ToolCommands::SpAndForce,
    blade_offset: BladeOffset::Firmware,
    motor_hold: false,
    setup_note: "Set !FS CMD to ON in GX-24 soft mode (hold Left, Right, and MENU while powering on) so software force settings take effect.",
    status_query: Some(CAMM1_STATUS_QUERY),
};

/// Cutters offered in the CutBear machine menu.
/// Roland PNC-900 profile.
///
/// Source: Roland PNC-900 User's Manual, sections 8 and 11. It is the one
/// CAMM-GL III machine these manual files document, so it is the profile the
/// `!ST` tool-select path is written for: a job selects the tool with `!ST0`
/// and sends no force, because the blade force is a front-panel slider.
/// Speed runs 10-200 mm/s, or 100 mm/s with DIP switch SW-8 ON; the 280 mm
/// maximum cutting area is narrower than the 50-305 mm loadable media width.
pub const PNC900: CutterProfile = CutterProfile {
    id: "roland-pnc-900",
    display_name: "Roland PNC-900",
    limits: CutterLimits {
        units_per_mm: 40,
        max_media_width_mm: 280.0,
        max_media_length_mm: 24_998.0,
        min_force_gf: 30,
        max_force_gf: 200,
        max_speed_mm_s: 200,
        default_force_gf: 80,
        default_speed_mm_s: 100,
        tool_stations: 1,
    },
    serial: CM24_SERIAL_CONFIG,
    protocol: Protocol::Hpgl,
    tool_commands: ToolCommands::Station,
    blade_offset: BladeOffset::Firmware,
    motor_hold: false,
    setup_note: "Set the blade force with the front-panel slider; CAMM-GL III has no force command.",
    status_query: Some(CAMM1_STATUS_QUERY),
};

pub const CUTTER_PROFILES: &[CutterProfile] = &[CAMM1_CM12, CAMM1_CM24, CAMM1_GX24, PNC900];

/// Finds a built-in profile by its stable identifier.
pub fn cutter_profile(id: &str) -> Option<&'static CutterProfile> {
    CUTTER_PROFILES.iter().find(|profile| profile.id == id)
}

/// The active machine and the custom settings that back the custom entry.
///
/// The effective [`CutterProfile`] is derived from this selection, so editing
/// custom limits cannot leave a stale profile behind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CutterSelection {
    active: ActiveCutter,
    custom: CustomCutter,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ActiveCutter {
    BuiltIn(CutterProfile),
    Custom,
}

impl Default for CutterSelection {
    fn default() -> Self {
        Self {
            active: ActiveCutter::BuiltIn(CAMM1_CM24),
            custom: CustomCutter::default(),
        }
    }
}

impl CutterSelection {
    /// The active machine, with custom limits sanitized.
    pub fn profile(&self) -> CutterProfile {
        match self.active {
            ActiveCutter::BuiltIn(profile) => profile,
            ActiveCutter::Custom => self.custom.profile(),
        }
    }

    /// Stable id of the active machine.
    pub fn id(&self) -> &'static str {
        match self.active {
            ActiveCutter::BuiltIn(profile) => profile.id,
            ActiveCutter::Custom => CUSTOM_CUTTER_ID,
        }
    }

    /// Human-readable name of the active machine.
    pub fn display_name(&self) -> &'static str {
        match self.active {
            ActiveCutter::BuiltIn(profile) => profile.display_name,
            ActiveCutter::Custom => CUSTOM_CUTTER_DISPLAY_NAME,
        }
    }

    /// Whether the custom cutter is active.
    pub fn is_custom(&self) -> bool {
        matches!(self.active, ActiveCutter::Custom)
    }

    /// Settings for the custom cutter, whether or not it is active.
    pub fn custom(&self) -> &CustomCutter {
        &self.custom
    }

    /// Mutable settings for the custom cutter, whether or not it is active.
    ///
    /// The profile is derived from these settings on every call to
    /// [`Self::profile`], so editing them cannot leave a stale profile.
    pub fn custom_mut(&mut self) -> &mut CustomCutter {
        &mut self.custom
    }

    /// Selects a built-in profile, preserving the custom settings.
    pub fn select_built_in(&mut self, profile: CutterProfile) {
        self.active = ActiveCutter::BuiltIn(profile);
    }

    /// Selects the custom cutter, preserving its settings.
    pub fn select_custom(&mut self) {
        self.custom.sanitize();
        self.active = ActiveCutter::Custom;
    }

    /// Replaces the saved custom settings.
    pub fn set_custom(&mut self, mut custom: CustomCutter) {
        custom.sanitize();
        self.custom = custom;
    }

    /// Clamps the stored custom settings to usable values.
    pub fn sanitize_custom(&mut self) {
        self.custom.sanitize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serial::{SerialFlowControl, SerialParity};
    use std::collections::HashSet;

    #[test]
    fn built_in_profiles_have_unique_ids_and_usable_limits() {
        let mut ids = HashSet::new();
        for profile in CUTTER_PROFILES {
            assert!(
                ids.insert(profile.id),
                "duplicate profile id {}",
                profile.id
            );
            assert!(profile.units_per_mm > 0);
            assert!(profile.max_media_width_mm > 0.0);
            assert!(profile.max_media_length_mm > 0.0);
            assert!(profile.min_force_gf <= profile.default_force_gf);
            assert!(profile.default_force_gf <= profile.max_force_gf);
            assert!(profile.default_speed_mm_s <= profile.max_speed_mm_s);
            assert!(profile.serial.baud_rate > 0);
            assert_eq!(profile.protocol, Protocol::Hpgl);
            // Each built-in follows its own manual: the CAMM-1 profiles send
            // `SP` and `!FS`, while the PNC-900 sends `!ST` and no force.
            match profile.tool_commands {
                ToolCommands::SpAndForce => assert!(profile.sends_force()),
                ToolCommands::Station => assert!(!profile.sends_force()),
            }
            assert!(profile.status_query.is_some());
        }
    }

    #[test]
    fn built_in_profiles_match_roland_manual_limits() {
        let expected = [
            (CAMM1_CM12, 280.0, 30, 200, 400),
            (CAMM1_CM24, 584.0, 30, 200, 400),
            (CAMM1_GX24, 584.0, 30, 250, 500),
            (PNC900, 280.0, 30, 200, 200),
        ];

        for (profile, width, min_force, max_force, max_speed) in expected {
            assert_eq!(profile.max_media_width_mm, width);
            assert_eq!(profile.max_media_length_mm, 24_998.0);
            assert_eq!(profile.min_force_gf, min_force);
            assert_eq!(profile.max_force_gf, max_force);
            assert_eq!(profile.max_speed_mm_s, max_speed);
            assert_eq!(profile.serial.baud_rate, 9_600);
            assert_eq!(profile.serial.parity, SerialParity::None);
            assert_eq!(profile.serial.stop_bits, 1);
            assert_eq!(profile.serial.flow_control, SerialFlowControl::RtsCts);
        }

        assert!(CAMM1_GX24.setup_note.contains("!FS CMD"));
        assert!(CAMM1_GX24.status_query.is_some());
        assert!(CAMM1_GX24.setup_note.contains("soft mode"));
    }

    #[test]
    fn tool_commands_name_their_machine_file_keys() {
        for commands in [ToolCommands::SpAndForce, ToolCommands::Station] {
            assert_eq!(ToolCommands::from_key(commands.key()), Some(commands));
        }
        assert_eq!(
            ToolCommands::from_key("CAMM-GL3"),
            Some(ToolCommands::Station)
        );
        assert_eq!(ToolCommands::from_key("klingon"), None);
        assert_eq!(
            ToolCommands::from_key("station"),
            None,
            "only the documented keys are keys"
        );
    }

    #[test]
    fn a_camm_gl3_profile_leaves_force_on_the_machine() {
        let profile = CutterProfile {
            tool_commands: ToolCommands::Station,
            ..CAMM1_CM24
        };

        assert!(!profile.sends_force(), "!ST profiles send no force");
        assert_eq!(CAMM1_CM24.tool_commands, ToolCommands::SpAndForce);
    }

    #[test]
    fn a_non_hpgl_stream_sends_no_camm_gl3_device_controls() {
        let gpgl = CutterProfile {
            protocol: Protocol::Gpgl,
            tool_commands: ToolCommands::Station,
            ..CAMM1_CM24
        };

        assert!(!gpgl.queries_buffer(), "GP-GL has no ESC.B query");
        assert_eq!(gpgl.abort_command(), None, "GP-GL has no ESC.K abort");
        assert!(PNC900.queries_buffer());
        assert_eq!(PNC900.abort_command(), Some(&b"\x1b.K"[..]));
    }

    #[test]
    fn the_blade_offset_command_is_opt_in_and_hpgl_only() {
        for profile in CUTTER_PROFILES {
            assert_eq!(profile.blade_offset, BladeOffset::Firmware);
            assert_eq!(profile.blade_offset_command(), None, "{}", profile.id);
        }
        for offset in [BladeOffset::Firmware, BladeOffset::Host] {
            assert_eq!(BladeOffset::from_key(offset.key()), Some(offset));
        }
        assert_eq!(BladeOffset::from_key("cutbear"), None);

        let host = CutterProfile {
            blade_offset: BladeOffset::Host,
            ..PNC900
        };
        assert_eq!(host.blade_offset_command(), Some(&b"!ZO0;"[..]));

        let gpgl = CutterProfile {
            protocol: Protocol::Gpgl,
            blade_offset: BladeOffset::Host,
            ..CAMM1_CM24
        };
        assert_eq!(gpgl.blade_offset_command(), None, "GP-GL has no !ZO");
    }

    #[test]
    fn motors_are_held_only_when_a_profile_asks() {
        for profile in CUTTER_PROFILES {
            assert!(!profile.motor_hold, "{} holds nothing", profile.id);
            assert_eq!(profile.motor_hold_command(), None);
            assert_eq!(profile.motor_release_command(), None);
        }

        let held = CutterProfile {
            motor_hold: true,
            ..CAMM1_CM24
        };
        assert_eq!(held.motor_hold_command(), Some(&b"!MC;"[..]));
        assert_eq!(held.motor_release_command(), Some(&b"!MC0;"[..]));

        // `!MC` is a CAMM-GL III instruction, so another dialect sends none
        // even when the flag is set.
        let gpgl = CutterProfile {
            protocol: Protocol::Gpgl,
            motor_hold: true,
            ..CAMM1_CM24
        };
        assert_eq!(gpgl.motor_hold_command(), None);
        assert_eq!(gpgl.motor_release_command(), None);
    }

    #[test]
    fn the_pnc_900_is_the_station_select_machine() {
        assert_eq!(PNC900.tool_commands, ToolCommands::Station);
        assert!(!PNC900.sends_force(), "the force is a panel slider");
        assert!(PNC900.queries_buffer(), "CAMM-GL III documents ESC.B");
        assert_eq!(PNC900.tool_stations, 1);
        assert!(PNC900.setup_note.contains("front-panel"));
    }

    #[test]
    fn profiles_can_be_found_by_id() {
        assert_eq!(cutter_profile(CAMM1_CM24.id), Some(&CAMM1_CM24));
        assert_eq!(cutter_profile(CAMM1_GX24.id), Some(&CAMM1_GX24));
        assert_eq!(cutter_profile(PNC900.id), Some(&PNC900));
        assert_eq!(cutter_profile("missing"), None);
    }

    #[test]
    fn custom_cutter_builds_a_camm_gl_profile_with_its_declared_dialect() {
        let custom = CustomCutter {
            limits: CutterLimits {
                units_per_mm: 20,
                max_media_width_mm: 610.0,
                max_media_length_mm: 1_500.0,
                min_force_gf: 40,
                max_force_gf: 300,
                max_speed_mm_s: 600,
                default_force_gf: 120,
                default_speed_mm_s: 250,
                tool_stations: 2,
            },
            serial: SerialConfig {
                baud_rate: 19_200,
                ..CM24_SERIAL_CONFIG
            },
            protocol: Protocol::Gpgl,
            tool_commands: ToolCommands::Station,
            motor_hold: true,
            blade_offset: BladeOffset::Host,
        };

        let profile = custom.profile();

        assert_eq!(profile.id, CUSTOM_CUTTER_ID);
        assert_eq!(profile.protocol, Protocol::Gpgl);
        assert_eq!(profile.tool_commands, ToolCommands::Station);
        assert!(profile.motor_hold);
        assert_eq!(profile.blade_offset, BladeOffset::Host);
        assert_eq!(profile.blade_offset_command(), None, "GP-GL has no !ZO");
        // The settings survive, but a GP-GL job has no `!MC` or `!ZO` to send.
        assert_eq!(profile.motor_hold_command(), None);
        assert_eq!(profile.motor_release_command(), None);
        assert_eq!(profile.units_per_mm, 20);
        assert_eq!(profile.max_media_width_mm, 610.0);
        assert_eq!(profile.max_media_length_mm, 1_500.0);
        assert_eq!(profile.default_settings(), CutterSettings::new(120, 250));
        assert_eq!(profile.tool_stations, 1);
        assert_eq!(profile.serial.baud_rate, 19_200);
    }

    #[test]
    fn an_unknown_saved_dialect_keeps_the_previous_hpgl_output() {
        use serde::de::IntoDeserializer;

        fn lenient(key: &str) -> Protocol {
            deserialize_protocol_lenient::<
                serde::de::value::StrDeserializer<'_, serde::de::value::Error>,
            >(key.into_deserializer())
            .expect("the lenient reader keeps the other settings")
        }

        assert_eq!(lenient("gpgl"), Protocol::Gpgl);
        assert_eq!(lenient("not-a-dialect"), Protocol::Hpgl);
    }

    #[test]
    fn an_hpgl_custom_cutter_keeps_its_tool_stations() {
        let custom = CustomCutter {
            limits: CutterLimits {
                tool_stations: 4,
                ..CutterLimits::default()
            },
            protocol: Protocol::Hpgl,
            ..CustomCutter::default()
        };

        assert_eq!(custom.profile().tool_stations, 4);
    }

    #[test]
    fn a_non_hpgl_custom_cutter_uses_one_tool_station() {
        let mut custom = CustomCutter {
            limits: CutterLimits {
                tool_stations: 4,
                ..CutterLimits::default()
            },
            protocol: Protocol::Gpgl,
            ..CustomCutter::default()
        };

        custom.sanitize();

        assert_eq!(custom.tool_stations, 1);
    }

    #[test]
    fn custom_cutter_speed_limits_are_whole_centimetres() {
        let mut custom = CustomCutter {
            limits: CutterLimits {
                max_speed_mm_s: 305,
                default_speed_mm_s: 995,
                ..CutterLimits::default()
            },
            ..CustomCutter::default()
        };

        custom.sanitize();

        assert_eq!(custom.max_speed_mm_s, 300);
        assert_eq!(custom.default_speed_mm_s, 300);
    }

    #[test]
    fn custom_cutter_clamps_invalid_fields() {
        let mut custom = CustomCutter {
            limits: CutterLimits {
                max_media_width_mm: f32::NAN,
                max_media_length_mm: 0.0,
                units_per_mm: 0,
                min_force_gf: 500,
                max_force_gf: 100,
                max_speed_mm_s: 0,
                default_force_gf: 1_000,
                default_speed_mm_s: 995,
                tool_stations: 0,
            },
            ..CustomCutter::default()
        };

        custom.sanitize();

        assert_eq!(custom.max_media_width_mm, 584.0);
        assert_eq!(custom.max_media_length_mm, CustomCutter::MIN_MEDIA_MM);
        assert_eq!(custom.units_per_mm, CustomCutter::MIN_UNITS_PER_MM);
        assert_eq!(custom.min_force_gf, 100);
        assert_eq!(custom.max_force_gf, 100);
        assert_eq!(custom.default_force_gf, 100);
        assert_eq!(custom.max_speed_mm_s, CustomCutter::MIN_SPEED_MM_S);
        assert_eq!(custom.default_speed_mm_s, CustomCutter::MIN_SPEED_MM_S);
        assert_eq!(custom.tool_stations, CustomCutter::MIN_TOOL_STATIONS);
    }

    #[test]
    fn selection_derives_custom_profile_without_a_sync_step() {
        let mut selection = CutterSelection::default();
        assert_eq!(selection.id(), CAMM1_CM24.id);

        selection.select_custom();
        {
            let custom = selection.custom_mut();
            custom.max_media_width_mm = 320.0;
            custom.units_per_mm = 20;
            custom.max_speed_mm_s = 305;
        }

        let profile = selection.profile();
        assert_eq!(profile.id, CUSTOM_CUTTER_ID);
        assert!(profile.status_query.is_none());
        assert_eq!(profile.max_media_width_mm, 320.0);
        assert_eq!(profile.units_per_mm, 20);
        assert_eq!(profile.max_speed_mm_s, 300);

        selection.select_built_in(CAMM1_CM12);
        assert_eq!(selection.profile().id, CAMM1_CM12.id);
        selection.select_custom();
        assert_eq!(selection.profile().max_media_width_mm, 320.0);
    }

    #[test]
    fn a_declared_dialect_survives_a_cutter_switch() {
        let mut selection = CutterSelection::default();
        selection.select_custom();
        selection.custom_mut().protocol = Protocol::Dmpl;

        selection.select_built_in(CAMM1_GX24);
        assert_eq!(selection.profile().protocol, Protocol::Hpgl);

        selection.select_custom();
        assert_eq!(selection.profile().protocol, Protocol::Dmpl);
    }

    #[test]
    fn job_speed_is_normalized_to_whole_centimetres() {
        let mut settings = CutterSettings::new(80, 305);

        settings.normalize_speed(400);
        assert_eq!(settings.speed_mm_s, 300);

        settings.speed_mm_s = 505;
        settings.normalize_speed(400);
        assert_eq!(settings.speed_mm_s, 400);
    }
}
