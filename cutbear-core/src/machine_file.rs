//! Declarative machine profiles, so a cutter can be added without a rebuild.
//!
//! A profile is one small `key = value` file in the machines directory:
//!
//! ```text
//! # CutBear machine profile.
//! id = graphtec-ce6000-60
//! name = Graphtec CE6000-60
//! units_per_mm = 40
//! max_media_width_mm = 610
//! max_media_length_mm = 24998
//! min_force_gf = 20
//! max_force_gf = 300
//! max_speed_mm_s = 1000
//! default_force_gf = 90
//! default_speed_mm_s = 300
//! baud_rate = 9600
//! flow_control = rts_cts
//! protocol = hpgl
//! note = Press ENTER to leave the menu, then send the cut.
//! ```
//!
//! `tool_commands` selects the tool instructions. It defaults to
//! `sp-and-force`, the `SP`/`!FS` pair the CAMM-1 CM and GX profiles send.
//! `camm-gl3` sends `!ST` (tool numbered from zero) and no force, which is
//! what the Roland PNC-900 manual documents; a machine file should ask for it
//! only when its own manual or a capture confirms that reading, because other
//! CAMM-GL III documentation describes `!ST` differently.
//!
//! `motor_hold = on` makes each CAMM-GL III job start with `!MC` and end with
//! `!MC 0`, holding the motors while the paths run and releasing them
//! afterwards. It defaults to `off`: the CAMM-GL II manual lists `!MC` as
//! spindle motor control (`!MC 0` keeps the motor off), while a third-party
//! CM-24 guide reads `!MC 1` as servo hold, so a machine file asks for it only
//! when that model wants it. The PNC-900 manual documents no `!MC`.
//!
//! `blade_offset = host` makes each job send `!ZO 0`, telling the cutter's
//! firmware to leave its own blade-offset compensation off because the job
//! already carries the compensation. It defaults to `firmware`, which sends
//! nothing: the PNC-900 manual has no `!ZO` (its offset is DIP switch SW-7) and
//! the CAMM-GL II manual names no offset command, so only the third-party
//! CM-24 guide documents the instruction and only a profile that asks for it
//! gets it.
//!
//! Every key is optional except `id` and `name`; a missing value keeps the
//! CAMM-1 default, and a file without `protocol` keeps the HP-GL / CAMM-GL
//! output this build sent before the key existed. Unknown keys are ignored so
//! a newer profile file still loads in an older build. A profile is offered
//! in the machine menu next to the built-in cutters, and selecting it applies
//! its limits, serial settings, and command dialect to the job.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::profile::{BladeOffset, CUSTOM_CUTTER_ID, CustomCutter, CutterLimits, ToolCommands};
use crate::protocols::Protocol;
use crate::serial::{CM24_SERIAL_CONFIG, SerialConfig, SerialFlowControl, SerialParity};

/// Most machine profiles loaded from the machines directory.
pub const MAX_MACHINES: usize = 64;

/// Environment variable that overrides the machines directory.
pub const MACHINES_DIR_ENV: &str = "CUTBEAR_MACHINES";

/// File extension read from the machines directory.
pub const MACHINE_FILE_EXTENSION: &str = "ini";

/// A cutter described by a profile file rather than a built-in constant.
#[derive(Clone, Debug, PartialEq)]
pub struct MachineProfile {
    /// Stable identifier stored in saved jobs.
    pub id: String,
    /// Name shown in the machine menu.
    pub name: String,
    /// Physical and tool limits.
    pub limits: CutterLimits,
    /// Serial settings used to open the machine.
    pub serial: SerialConfig,
    /// Command dialect the machine accepts.
    pub protocol: Protocol,
    /// Whether the machine takes `SP` and `!FS`, or CAMM-GL III `!ST`.
    pub tool_commands: ToolCommands,
    /// Who compensates the blade offset: the firmware, or the host with
    /// `!ZO 0`.
    pub blade_offset: BladeOffset,
    /// Whether jobs hold the motors with `!MC` until they end.
    pub motor_hold: bool,
    /// Setup step the operator must perform on the machine.
    pub note: String,
}

impl MachineProfile {
    /// Parses one profile file.
    pub fn parse(source: &str) -> Result<Self, MachineFileError> {
        let mut id: Option<String> = None;
        let mut name: Option<String> = None;
        let mut note = String::new();
        let mut limits = CutterLimits::default();
        let mut serial = CM24_SERIAL_CONFIG;
        let mut protocol = Protocol::Hpgl;
        let mut tool_commands = ToolCommands::SpAndForce;
        let mut motor_hold = false;
        let mut blade_offset = BladeOffset::Firmware;

        for (index, raw) in source.lines().enumerate() {
            let line_number = index + 1;
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(MachineFileError::Malformed { line: line_number });
            };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            if key == "note" {
                note = value.to_string();
                continue;
            }
            if value.is_empty() {
                return Err(MachineFileError::EmptyValue {
                    key: key.clone(),
                    line: line_number,
                });
            }
            match key.as_str() {
                "id" => id = Some(value.to_string()),
                "name" => name = Some(value.to_string()),
                "units_per_mm" => limits.units_per_mm = unsigned(key.as_str(), value, line_number)?,
                "max_media_width_mm" => {
                    limits.max_media_width_mm = number(key.as_str(), value, line_number)?
                }
                "max_media_length_mm" => {
                    limits.max_media_length_mm = number(key.as_str(), value, line_number)?
                }
                "min_force_gf" => limits.min_force_gf = unsigned(key.as_str(), value, line_number)?,
                "max_force_gf" => limits.max_force_gf = unsigned(key.as_str(), value, line_number)?,
                "max_speed_mm_s" => {
                    limits.max_speed_mm_s = unsigned(key.as_str(), value, line_number)?
                }
                "default_force_gf" => {
                    limits.default_force_gf = unsigned(key.as_str(), value, line_number)?
                }
                "default_speed_mm_s" => {
                    limits.default_speed_mm_s = unsigned(key.as_str(), value, line_number)?
                }
                "baud_rate" => serial.baud_rate = unsigned(key.as_str(), value, line_number)?,
                "stop_bits" => serial.stop_bits = unsigned(key.as_str(), value, line_number)?,
                "parity" => serial.parity = parity(value, line_number)?,
                "flow_control" => serial.flow_control = flow_control(value, line_number)?,
                "protocol" => protocol = protocol_value(value, line_number)?,
                "tool_commands" => {
                    tool_commands = tool_commands_value(value, line_number)?;
                }
                "motor_hold" => motor_hold = on_off_value(value, line_number)?,
                "blade_offset" => blade_offset = blade_offset_value(value, line_number)?,
                "write_timeout_ms" => {
                    let millis: u64 = unsigned(key.as_str(), value, line_number)?;
                    serial.write_timeout = Duration::from_millis(millis);
                }
                // A newer profile may know keys this build does not.
                _ => {}
            }
        }

        let Some(id) = id else {
            return Err(MachineFileError::MissingId);
        };
        let Some(name) = name else {
            return Err(MachineFileError::MissingName);
        };
        if id == CUSTOM_CUTTER_ID {
            return Err(MachineFileError::ReservedId);
        }
        validate(MachineProfile {
            id,
            name,
            limits,
            serial,
            protocol,
            tool_commands,
            blade_offset,
            motor_hold,
            note,
        })
    }

    /// The custom-cutter settings this machine applies to a job.
    pub fn cutter(&self) -> CustomCutter {
        CustomCutter {
            limits: self.limits,
            serial: self.serial,
            protocol: self.protocol,
            tool_commands: self.tool_commands,
            motor_hold: self.motor_hold,
            blade_offset: self.blade_offset,
        }
    }
}

fn validate(profile: MachineProfile) -> Result<MachineProfile, MachineFileError> {
    let mut normalized = profile.cutter();
    normalized.sanitize();
    for (key, accepted, given) in [
        (
            "units_per_mm",
            normalized.units_per_mm as f32,
            profile.limits.units_per_mm as f32,
        ),
        (
            "max_media_width_mm",
            normalized.max_media_width_mm,
            profile.limits.max_media_width_mm,
        ),
        (
            "max_media_length_mm",
            normalized.max_media_length_mm,
            profile.limits.max_media_length_mm,
        ),
        (
            "min_force_gf",
            normalized.min_force_gf as f32,
            profile.limits.min_force_gf as f32,
        ),
        (
            "max_force_gf",
            normalized.max_force_gf as f32,
            profile.limits.max_force_gf as f32,
        ),
        (
            "max_speed_mm_s",
            normalized.max_speed_mm_s as f32,
            profile.limits.max_speed_mm_s as f32,
        ),
        (
            "default_force_gf",
            normalized.default_force_gf as f32,
            profile.limits.default_force_gf as f32,
        ),
        (
            "default_speed_mm_s",
            normalized.default_speed_mm_s as f32,
            profile.limits.default_speed_mm_s as f32,
        ),
        (
            "baud_rate",
            normalized.serial.baud_rate as f32,
            profile.serial.baud_rate as f32,
        ),
    ] {
        if (accepted - given).abs() > 1.0e-3 {
            return Err(MachineFileError::OutOfRange { key });
        }
    }
    Ok(MachineProfile {
        limits: normalized.limits,
        serial: normalized.serial,
        ..profile
    })
}

fn number(key: &str, value: &str, line: usize) -> Result<f32, MachineFileError> {
    value
        .parse::<f32>()
        .map_err(|_| MachineFileError::NotANumber {
            key: key.to_string(),
            line,
        })
}

fn unsigned<T>(key: &str, value: &str, line: usize) -> Result<T, MachineFileError>
where
    T: std::str::FromStr,
{
    value
        .parse::<T>()
        .map_err(|_| MachineFileError::NotANumber {
            key: key.to_string(),
            line,
        })
}

fn parity(value: &str, line: usize) -> Result<SerialParity, MachineFileError> {
    match value.to_ascii_lowercase().as_str() {
        "none" => Ok(SerialParity::None),
        "even" => Ok(SerialParity::Even),
        "odd" => Ok(SerialParity::Odd),
        other => Err(MachineFileError::NotAChoice {
            key: "parity".to_string(),
            value: other.to_string(),
            line,
        }),
    }
}

fn tool_commands_value(value: &str, line: usize) -> Result<ToolCommands, MachineFileError> {
    ToolCommands::from_key(value).ok_or_else(|| MachineFileError::NotAChoice {
        key: "tool_commands".to_string(),
        value: value.to_string(),
        line,
    })
}

fn blade_offset_value(value: &str, line: usize) -> Result<BladeOffset, MachineFileError> {
    BladeOffset::from_key(value).ok_or_else(|| MachineFileError::NotAChoice {
        key: "blade_offset".to_string(),
        value: value.to_string(),
        line,
    })
}

fn on_off_value(value: &str, line: usize) -> Result<bool, MachineFileError> {
    match value.to_ascii_lowercase().as_str() {
        "on" => Ok(true),
        "off" => Ok(false),
        other => Err(MachineFileError::NotAChoice {
            key: "motor_hold".to_string(),
            value: other.to_string(),
            line,
        }),
    }
}

fn protocol_value(value: &str, line: usize) -> Result<Protocol, MachineFileError> {
    Protocol::from_key(value).ok_or_else(|| MachineFileError::NotAChoice {
        key: "protocol".to_string(),
        value: value.to_string(),
        line,
    })
}

fn flow_control(value: &str, line: usize) -> Result<SerialFlowControl, MachineFileError> {
    match value.to_ascii_lowercase().as_str() {
        "none" => Ok(SerialFlowControl::None),
        "xon_xoff" | "xonxoff" => Ok(SerialFlowControl::XonXoff),
        "rts_cts" | "rtscts" => Ok(SerialFlowControl::RtsCts),
        other => Err(MachineFileError::NotAChoice {
            key: "flow_control".to_string(),
            value: other.to_string(),
            line,
        }),
    }
}

/// Reads every profile in `directory`, sorted by file name.
///
/// A missing directory is not an error: the built-in cutters still work and
/// nothing has to be installed. Every file that cannot be read or parsed is
/// returned as a warning naming the file, so one bad profile cannot hide the
/// rest.
pub fn load_machine_profiles(directory: &Path) -> (Vec<MachineProfile>, Vec<String>) {
    let mut profiles: Vec<MachineProfile> = Vec::new();
    let mut warnings = Vec::new();
    let Ok(entries) = fs::read_dir(directory) else {
        return (profiles, warnings);
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|value| value.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case(MACHINE_FILE_EXTENSION))
        })
        .collect();
    paths.sort();

    for path in paths {
        if profiles.len() >= MAX_MACHINES {
            warnings.push(format!(
                "Only the first {MAX_MACHINES} machine profiles were loaded"
            ));
            break;
        }
        let label = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("machine profile")
            .to_string();
        let source = match fs::read_to_string(&path) {
            Ok(source) => source,
            Err(error) => {
                warnings.push(format!("{label}: {error}"));
                continue;
            }
        };
        match MachineProfile::parse(&source) {
            Ok(profile) => {
                if profiles.iter().any(|loaded| loaded.id == profile.id) {
                    warnings.push(format!(
                        "{label}: the machine id {} is already loaded",
                        profile.id
                    ));
                    continue;
                }
                profiles.push(profile);
            }
            Err(error) => warnings.push(format!("{label}: {error}")),
        }
    }
    (profiles, warnings)
}

/// Directory searched for machine profiles.
///
/// `CUTBEAR_MACHINES` overrides it, then `$XDG_CONFIG_HOME/cutbear/machines`,
/// then `~/.config/cutbear/machines`.
pub fn machines_directory() -> Option<PathBuf> {
    if let Some(directory) = std::env::var_os(MACHINES_DIR_ENV) {
        return Some(PathBuf::from(directory));
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config.join("cutbear").join("machines"))
}

/// Why a machine profile file could not be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MachineFileError {
    /// A line has no `key = value` pair.
    Malformed {
        /// One-based line number.
        line: usize,
    },
    /// A value is missing after the `=`.
    EmptyValue {
        /// Lower-case key.
        key: String,
        /// One-based line number.
        line: usize,
    },
    /// A value is not a number.
    NotANumber {
        /// Lower-case key.
        key: String,
        /// One-based line number.
        line: usize,
    },
    /// A choice value is not one of the accepted names.
    NotAChoice {
        /// Lower-case key.
        key: String,
        /// The rejected value.
        value: String,
        /// One-based line number.
        line: usize,
    },
    /// The profile has no `id`.
    MissingId,
    /// The profile has no `name`.
    MissingName,
    /// The profile reuses the custom cutter's identifier.
    ReservedId,
    /// A value is outside the range the encoder and transport accept.
    OutOfRange {
        /// Lower-case key.
        key: &'static str,
    },
}

impl std::fmt::Display for MachineFileError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed { line } => write!(out, "line {line} is not key = value"),
            Self::EmptyValue { key, line } => write!(out, "line {line} has no value for {key}"),
            Self::NotANumber { key, line } => write!(out, "line {line} has no number for {key}"),
            Self::NotAChoice { key, value, line } => {
                write!(out, "line {line} has an unknown {key} value {value}")
            }
            Self::MissingId => write!(out, "the profile has no id"),
            Self::MissingName => write!(out, "the profile has no name"),
            Self::ReservedId => {
                write!(
                    out,
                    "the id {CUSTOM_CUTTER_ID} is reserved for the custom cutter"
                )
            }
            Self::OutOfRange { key } => write!(out, "{key} is outside the usable range"),
        }
    }
}

impl std::error::Error for MachineFileError {}

#[cfg(test)]
mod tests {
    use super::*;

    const GRAPHTEC: &str = "\
# CutBear machine profile.
id = graphtec-ce6000-60
name = Graphtec CE6000-60   # trailing comments are ignored
units_per_mm = 20
max_media_width_mm = 610
max_media_length_mm = 20000
min_force_gf = 20
max_force_gf = 300
max_speed_mm_s = 1000
default_force_gf = 90
default_speed_mm_s = 300
baud_rate = 9600
parity = even
flow_control = xon_xoff
write_timeout_ms = 4000
note = Press ENTER to leave the menu.
";

    #[test]
    fn a_profile_file_builds_a_machine() {
        let profile = MachineProfile::parse(GRAPHTEC).expect("the profile parses");

        assert_eq!(profile.id, "graphtec-ce6000-60");
        assert_eq!(profile.name, "Graphtec CE6000-60");
        assert_eq!(profile.limits.units_per_mm, 20);
        assert_eq!(profile.limits.max_media_width_mm, 610.0);
        assert_eq!(profile.limits.max_media_length_mm, 20_000.0);
        assert_eq!(profile.serial.parity, SerialParity::Even);
        assert_eq!(profile.serial.flow_control, SerialFlowControl::XonXoff);
        assert_eq!(profile.serial.write_timeout, Duration::from_millis(4_000));
        assert_eq!(profile.note, "Press ENTER to leave the menu.");
        assert_eq!(profile.cutter().limits, profile.limits);
        assert_eq!(profile.protocol, Protocol::Hpgl);
        assert_eq!(profile.cutter().protocol, Protocol::Hpgl);
    }

    #[test]
    fn a_profile_declares_the_dialect_its_machine_accepts() {
        let profile =
            MachineProfile::parse("id = gpgl-cutter\nname = GP-GL cutter\nprotocol = GP-GL\n")
                .expect("the profile parses");

        assert_eq!(profile.protocol, Protocol::Gpgl);
        assert_eq!(profile.cutter().protocol, Protocol::Gpgl);
    }

    #[test]
    fn a_profile_declares_the_tool_commands_its_machine_accepts() {
        let profile =
            MachineProfile::parse("id = pnc-900\nname = PNC-900\ntool_commands = camm-gl3\n")
                .expect("the profile parses");

        assert_eq!(profile.tool_commands, ToolCommands::Station);
        assert_eq!(
            profile.cutter().profile().tool_commands,
            ToolCommands::Station,
            "the machine's stream selection reaches the encoder"
        );
    }

    #[test]
    fn missing_keys_keep_the_camm_defaults() {
        let profile = MachineProfile::parse("id = simple\nname = Simple cutter\n")
            .expect("a minimal profile parses");

        assert_eq!(profile.limits, CutterLimits::default());
        assert_eq!(profile.serial, CM24_SERIAL_CONFIG);
        assert_eq!(profile.protocol, Protocol::Hpgl);
        assert_eq!(profile.tool_commands, ToolCommands::SpAndForce);
        assert!(profile.note.is_empty());
    }

    #[test]
    fn unknown_keys_and_comments_are_ignored() {
        let profile = MachineProfile::parse(
            "# A newer file may carry more keys.\nid = next\nname = Next\nspindle_rpm = 12000\n",
        )
        .expect("the profile parses");

        assert_eq!(profile.id, "next");
    }

    #[test]
    fn broken_files_name_the_problem() {
        assert_eq!(
            MachineProfile::parse("name = No id\n"),
            Err(MachineFileError::MissingId)
        );
        assert_eq!(
            MachineProfile::parse("id = no-name\n"),
            Err(MachineFileError::MissingName)
        );
        assert_eq!(
            MachineProfile::parse("id = a\nname = A\nno equals here\n"),
            Err(MachineFileError::Malformed { line: 3 })
        );
        assert!(matches!(
            MachineProfile::parse("id = a\nname = A\nunits_per_mm = forty\n"),
            Err(MachineFileError::NotANumber { line: 3, .. })
        ));
        assert!(matches!(
            MachineProfile::parse("id = a\nname = A\nparity = maybe\n"),
            Err(MachineFileError::NotAChoice { line: 3, .. })
        ));
        assert!(matches!(
            MachineProfile::parse("id = a\nname = A\nprotocol = klingon\n"),
            Err(MachineFileError::NotAChoice { key, line: 3, .. }) if key == "protocol"
        ));
        assert!(matches!(
            MachineProfile::parse("id = a\nname = A\ntool_commands = klingon\n"),
            Err(MachineFileError::NotAChoice { key, line: 3, .. }) if key == "tool_commands"
        ));
        assert!(matches!(
            MachineProfile::parse("id = a\nname = A\nunits_per_mm = 0\n"),
            Err(MachineFileError::OutOfRange {
                key: "units_per_mm"
            })
        ));
        assert_eq!(
            MachineProfile::parse("id = custom-cutter\nname = Clash\n"),
            Err(MachineFileError::ReservedId)
        );
        assert_eq!(
            MachineProfile::parse("id = quiet\nname = Quiet\nnote =\n"),
            Ok(MachineProfile {
                id: "quiet".to_string(),
                name: "Quiet".to_string(),
                limits: CutterLimits::default(),
                serial: CM24_SERIAL_CONFIG,
                protocol: Protocol::Hpgl,
                tool_commands: ToolCommands::SpAndForce,
                blade_offset: BladeOffset::Firmware,
                motor_hold: false,
                note: String::new(),
            })
        );
    }

    #[test]
    fn a_profile_turns_the_firmware_blade_offset_off_only_when_it_asks() {
        let host =
            MachineProfile::parse("id = host\nname = Host\nblade_offset = host\n").expect("parse");
        assert_eq!(host.blade_offset, BladeOffset::Host);
        assert_eq!(
            host.cutter().profile().blade_offset_command(),
            Some(&b"!ZO0;"[..])
        );

        let plain =
            MachineProfile::parse("id = plain\nname = Plain\n").expect("defaults should parse");
        assert_eq!(plain.blade_offset, BladeOffset::Firmware);
        assert_eq!(plain.cutter().profile().blade_offset_command(), None);

        assert_eq!(
            MachineProfile::parse("id = a\nname = A\nblade_offset = maybe\n"),
            Err(MachineFileError::NotAChoice {
                key: "blade_offset".to_string(),
                value: "maybe".to_string(),
                line: 3,
            })
        );
    }

    #[test]
    fn a_profile_holds_its_motors_only_when_it_asks() {
        let held = MachineProfile::parse(
            "id = holder\nname = Holder\ntool_commands = camm-gl3\nmotor_hold = on\n",
        )
        .expect("motor_hold should parse");
        assert!(held.motor_hold);
        assert!(held.cutter().profile().motor_hold);

        let quiet =
            MachineProfile::parse("id = quiet\nname = Quiet\n").expect("defaults should parse");
        assert!(!quiet.motor_hold, "a profile holds nothing by default");

        assert_eq!(
            MachineProfile::parse("id = a\nname = A\nmotor_hold = maybe\n"),
            Err(MachineFileError::NotAChoice {
                key: "motor_hold".to_string(),
                value: "maybe".to_string(),
                line: 3,
            })
        );
    }

    #[test]
    fn a_directory_loads_every_profile_and_warns_about_the_rest() {
        let directory =
            std::env::temp_dir().join(format!("cutbear-machines-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).expect("create the machines directory");
        fs::write(directory.join("graphtec.ini"), GRAPHTEC).expect("write a profile");
        fs::write(
            directory.join("silhouette.ini"),
            "id = silhouette-cameo4\nname = Silhouette CAMEO 4\nunits_per_mm = 20\nprotocol = dmpl\n",
        )
        .expect("write a second profile");
        fs::write(directory.join("broken.ini"), "id = broken\n").expect("write a broken profile");
        fs::write(directory.join("readme.txt"), "not a profile").expect("write a text file");

        let (profiles, warnings) = load_machine_profiles(&directory);

        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].id, "graphtec-ce6000-60");
        assert_eq!(profiles[0].protocol, Protocol::Hpgl);
        assert_eq!(profiles[1].id, "silhouette-cameo4");
        assert_eq!(profiles[1].protocol, Protocol::Dmpl);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].starts_with("broken.ini:"));
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_missing_directory_loads_nothing_without_a_warning() {
        let directory =
            std::env::temp_dir().join(format!("cutbear-missing-{}", std::process::id()));

        let (profiles, warnings) = load_machine_profiles(&directory);

        assert!(profiles.is_empty());
        assert!(warnings.is_empty());
    }
}
