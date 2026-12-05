//! Headless CutBear commands for scripted inspection, preflight, and protocol
//! export. The CLI uses the same `cutbear-core` pipeline as the desktop app.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use cutbear_core::{
    Bounds, CAMM1_CM24, CutJob, CutUnits, CutterProfile, CutterSettings, MATERIAL_PRESETS,
    PreflightOptions, ProductionSettings, Protocol, SessionCapture, TcpTransport, Transport,
    apply_production, calibration_pattern, check_import_file, encode_protocol,
    import_through_child, inspect, load_dxf, load_eps, load_pdf, material, send_cups_raw,
    write_protocol_file,
};
use cutbear_plotter::{CutLayout, CutPlan, SerialTransport, build_cut_plan, cut_layers};
use editor_core::{CanvasDoc, load_image_file, load_rpsd_file};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args
        .first()
        .is_some_and(|arg| arg == cutbear_core::IMPORT_WORKER_ARG)
    {
        let (Some(input), Some(output)) = (args.get(1), args.get(2)) else {
            eprintln!("cutbear-cli: the import worker needs input and output paths");
            return ExitCode::FAILURE;
        };
        return match cutbear_core::convert_import_to_rpsd(Path::new(input), Path::new(output)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("cutbear-cli: {error}");
                ExitCode::FAILURE
            }
        };
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cutbear-cli: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let (units, args) = split_units(args)?;
    let Some(command) = args.first() else {
        print_help();
        return Ok(());
    };
    match command.as_str() {
        "-h" | "--help" | "help" => {
            print_help();
            Ok(())
        }
        "inspect" => {
            let path = args.get(1).ok_or("inspect needs a file path")?;
            cmd_inspect(Path::new(path))
        }
        "preflight" => {
            let path = args.get(1).ok_or("preflight needs a file path")?;
            cmd_preflight(Path::new(path), &args[2..], units)
        }
        "encode" => {
            let path = args.get(1).ok_or("encode needs an input file")?;
            let output = args.get(2).ok_or("encode needs an output file")?;
            cmd_encode(Path::new(path), Path::new(output), &args[3..], units)
        }
        "send" => {
            let path = args.get(1).ok_or("send needs an input file")?;
            cmd_send(Path::new(path), &args[2..], units)
        }
        "capture" => {
            let path = args.get(1).ok_or("capture needs an input file")?;
            let output = args.get(2).ok_or("capture needs an output capture file")?;
            cmd_capture(Path::new(path), Path::new(output), &args[3..], units)
        }
        "replay" => {
            let path = args.get(1).ok_or("replay needs a capture file")?;
            cmd_replay(Path::new(path), &args[2..])
        }
        "calibrate" => {
            let output = args.get(1).ok_or("calibrate needs an output file path")?;
            cmd_calibrate(Path::new(output), units)
        }
        "materials" => {
            cmd_materials(units);
            Ok(())
        }
        "protocols" => {
            for protocol in [Protocol::Hpgl, Protocol::Gpgl, Protocol::Dmpl] {
                println!("{:<5} {}", protocol.key(), protocol.label());
            }
            Ok(())
        }
        other => Err(format!("unknown command '{other}'. Use --help.")),
    }
}

fn cmd_inspect(path: &Path) -> Result<(), String> {
    let doc = load_document(path)?;
    println!("Name: {}", doc.name);
    println!(
        "Canvas: {} x {} px at {:.2} dpi",
        doc.width, doc.height, doc.dpi
    );
    println!("Layers:");
    for layer in cut_layers(&doc) {
        println!(
            "{}{} [{}{}{}]",
            "  ".repeat(layer.depth + 1),
            layer.name,
            if layer.visible { "visible" } else { "hidden" },
            if layer.cuttable { ", cuttable" } else { "" },
            if layer.is_svg { ", SVG" } else { "" }
        );
    }
    Ok(())
}

fn cmd_preflight(path: &Path, args: &[String], units: CutUnits) -> Result<(), String> {
    let mut options = PreflightOptions::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--tiny" => {
                let value = args
                    .get(index + 1)
                    .ok_or("--tiny needs a length in the selected units")?;
                options.tiny_feature_mm = parse_length(value, "--tiny", units)?;
                index += 2;
            }
            other => return Err(format!("unknown preflight option '{other}'")),
        }
    }

    let (_, plan, report, layout, _) = build_prepared_plan(path, ProductionSettings::default())?;
    print_plan_summary(&plan, &report, &layout, units);
    let media = Bounds {
        min_x: 0.0,
        min_y: 0.0,
        max_x: layout.media_width_mm,
        max_y: layout.media_height_mm,
    };
    let preflight = inspect(
        &plan.job,
        PreflightOptions {
            media: Some(media),
            units,
            ..options
        },
    );
    println!("{}", preflight.summary());
    for issue in &preflight.issues {
        println!("  [{}] {}", severity_label(issue.severity), issue.message);
    }
    if preflight.has_errors() {
        return Err("preflight has blocking errors".to_string());
    }
    Ok(())
}

fn cmd_encode(path: &Path, output: &Path, args: &[String], units: CutUnits) -> Result<(), String> {
    let (protocol, production) = parse_encode_options(args, units)?;
    let (encoded, protocol, _, _) = prepare_and_encode(path, protocol, production, units)?;
    write_protocol_file(output, &encoded)
        .map_err(|error| format!("could not write {}: {error}", output.display()))?;
    println!(
        "Wrote {} ({}, {} bytes)",
        output.display(),
        protocol.label(),
        encoded.len()
    );
    Ok(())
}

fn cmd_send(path: &Path, args: &[String], units: CutUnits) -> Result<(), String> {
    let (protocol, production, tcp, cups, serial) = parse_send_options(args, units)?;
    if tcp.is_none() && cups.is_none() && serial.is_none() {
        return Err("send needs --serial port, --tcp host:port, or --cups queue".to_string());
    }
    let (encoded, protocol, _, _) = prepare_and_encode(path, protocol, production, units)?;
    if let Some(address) = tcp {
        let mut transport = TcpTransport::connect(&address, Duration::from_secs(5))
            .map_err(|error| format!("could not connect to {address}: {error}"))?;
        transport
            .write_all(encoded.as_bytes())
            .map_err(|error| format!("could not write to {address}: {error}"))?;
        transport
            .flush()
            .map_err(|error| format!("could not flush {address}: {error}"))?;
        println!(
            "Sent {} bytes to {address} as {}",
            encoded.len(),
            protocol.label()
        );
    }
    if let Some(port) = serial.as_deref() {
        let mut transport = SerialTransport::open(port, CAMM1_CM24.serial)
            .map_err(|error| format!("could not open serial port {port}: {error}"))?;
        transport
            .write_all(encoded.as_bytes())
            .map_err(|error| format!("could not write to {port}: {error}"))?;
        transport
            .flush()
            .map_err(|error| format!("could not flush {port}: {error}"))?;
        println!(
            "Sent {} bytes to {port} as {}",
            encoded.len(),
            protocol.label()
        );
    }
    if let Some(queue) = cups.as_deref() {
        send_cups_raw(queue, &encoded)?;
        println!("Sent {} bytes to CUPS queue {queue}", encoded.len());
    }
    Ok(())
}

fn cmd_capture(path: &Path, output: &Path, args: &[String], units: CutUnits) -> Result<(), String> {
    let (protocol, production) = parse_encode_options(args, units)?;
    let (encoded, protocol, profile, job) = prepare_and_encode(path, protocol, production, units)?;
    let capture = SessionCapture::new(&profile, &job, encoded);
    std::fs::write(output, capture.write())
        .map_err(|error| format!("could not write {}: {error}", output.display()))?;
    println!(
        "Wrote {} ({} paths, {}, {} bytes)",
        output.display(),
        job.polylines.len(),
        protocol.label(),
        capture.stream.len()
    );
    Ok(())
}

fn cmd_replay(path: &Path, args: &[String]) -> Result<(), String> {
    let source = std::fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let capture =
        SessionCapture::parse(&source).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut serial = None;
    let mut tcp = None;
    let mut cups = None;
    let mut output = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--serial" => {
                serial = Some(
                    args.get(index + 1)
                        .ok_or("--serial needs a device path")?
                        .clone(),
                );
                index += 2;
            }
            "--tcp" => {
                tcp = Some(args.get(index + 1).ok_or("--tcp needs host:port")?.clone());
                index += 2;
            }
            "--cups" => {
                cups = Some(
                    args.get(index + 1)
                        .ok_or("--cups needs a queue name")?
                        .clone(),
                );
                index += 2;
            }
            "--write" => {
                output = Some(
                    args.get(index + 1)
                        .ok_or("--write needs an output file path")?
                        .clone(),
                );
                index += 2;
            }
            other => return Err(format!("unknown replay option '{other}'")),
        }
    }
    if serial.is_none() && tcp.is_none() && cups.is_none() && output.is_none() {
        return Err(
            "replay needs --serial port, --tcp host:port, --cups queue, or --write file"
                .to_string(),
        );
    }

    println!(
        "Replaying {} ({} passes, {} bytes) as {}",
        capture.profile_name,
        capture.passes,
        capture.stream.len(),
        capture.protocol.label()
    );
    if let Some(output) = output {
        std::fs::write(&output, capture.stream.as_bytes())
            .map_err(|error| format!("could not write {output}: {error}"))?;
        println!("Wrote {} bytes to {output}", capture.stream.len());
    }
    if let Some(address) = tcp {
        let mut transport = TcpTransport::connect(&address, Duration::from_secs(5))
            .map_err(|error| format!("could not connect to {address}: {error}"))?;
        capture
            .replay(&mut transport)
            .map_err(|error| error.to_string())?;
        println!("Replayed {} bytes to {address}", capture.stream.len());
    }
    if let Some(port) = serial {
        let mut transport = SerialTransport::open(&port, capture.serial)
            .map_err(|error| format!("could not open serial port {port}: {error}"))?;
        capture
            .replay(&mut transport)
            .map_err(|error| error.to_string())?;
        println!("Replayed {} bytes to {port}", capture.stream.len());
    }
    if let Some(queue) = cups {
        send_cups_raw(&queue, &capture.stream)?;
        println!(
            "Replayed {} bytes to CUPS queue {queue}",
            capture.stream.len()
        );
    }
    Ok(())
}

fn parse_encode_options(
    args: &[String],
    units: CutUnits,
) -> Result<(Option<Protocol>, ProductionSettings), String> {
    let mut production = ProductionSettings::default();
    let mut protocol = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--protocol" => {
                let value = args
                    .get(index + 1)
                    .ok_or("--protocol needs hpgl, gpgl, or dmpl")?;
                protocol = Some(
                    Protocol::from_key(value)
                        .ok_or_else(|| format!("unknown protocol '{value}'"))?,
                );
                index += 2;
            }
            "--material" => {
                let value = args
                    .get(index + 1)
                    .ok_or("--material needs a preset id; run materials")?;
                let preset = material(value)
                    .ok_or_else(|| format!("unknown material '{value}'; run materials"))?;
                production = preset.production();
                index += 2;
            }
            "--passes" => {
                production.passes = parse_u8(
                    args.get(index + 1).ok_or("--passes needs a value")?,
                    "--passes",
                )?;
                index += 2;
            }
            "--offset" => {
                production.blade_offset_mm = parse_length(
                    args.get(index + 1).ok_or("--offset needs a value")?,
                    "--offset",
                    units,
                )?;
                index += 2;
            }
            "--overcut" => {
                production.overcut_mm = parse_length(
                    args.get(index + 1).ok_or("--overcut needs a value")?,
                    "--overcut",
                    units,
                )?;
                index += 2;
            }
            "--weed-box" => {
                production.weed_box = true;
                index += 1;
            }
            "--weed-margin" => {
                production.weed_margin_mm = parse_length(
                    args.get(index + 1).ok_or("--weed-margin needs a value")?,
                    "--weed-margin",
                    units,
                )?;
                index += 2;
            }
            "--weed-split-horizontal" => {
                production.weed_split_horizontal = true;
                index += 1;
            }
            "--weed-split-vertical" => {
                production.weed_split_vertical = true;
                index += 1;
            }
            "--no-order" => {
                production.optimize_order = false;
                index += 1;
            }
            "--weld" => {
                production.weld_paths = true;
                index += 1;
            }
            other => return Err(format!("unknown encode option '{other}'")),
        }
    }
    production.sanitize();
    Ok((protocol, production))
}

type SendOptions = (
    Option<Protocol>,
    ProductionSettings,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn parse_send_options(args: &[String], units: CutUnits) -> Result<SendOptions, String> {
    let mut production = ProductionSettings::default();
    let mut protocol = None;
    let mut tcp = None;
    let mut cups = None;
    let mut serial = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--protocol" => {
                let value = args
                    .get(index + 1)
                    .ok_or("--protocol needs hpgl, gpgl, or dmpl")?;
                protocol = Some(
                    Protocol::from_key(value)
                        .ok_or_else(|| format!("unknown protocol '{value}'"))?,
                );
                index += 2;
            }
            "--material" => {
                let value = args
                    .get(index + 1)
                    .ok_or("--material needs a preset id; run materials")?;
                let preset = material(value)
                    .ok_or_else(|| format!("unknown material '{value}'; run materials"))?;
                production = preset.production();
                index += 2;
            }
            "--passes" => {
                production.passes = parse_u8(
                    args.get(index + 1).ok_or("--passes needs a value")?,
                    "--passes",
                )?;
                index += 2;
            }
            "--offset" => {
                production.blade_offset_mm = parse_length(
                    args.get(index + 1).ok_or("--offset needs a value")?,
                    "--offset",
                    units,
                )?;
                index += 2;
            }
            "--overcut" => {
                production.overcut_mm = parse_length(
                    args.get(index + 1).ok_or("--overcut needs a value")?,
                    "--overcut",
                    units,
                )?;
                index += 2;
            }
            "--weed-box" => {
                production.weed_box = true;
                index += 1;
            }
            "--weed-margin" => {
                production.weed_margin_mm = parse_length(
                    args.get(index + 1).ok_or("--weed-margin needs a value")?,
                    "--weed-margin",
                    units,
                )?;
                index += 2;
            }
            "--weed-split-horizontal" => {
                production.weed_split_horizontal = true;
                index += 1;
            }
            "--weed-split-vertical" => {
                production.weed_split_vertical = true;
                index += 1;
            }
            "--no-order" => {
                production.optimize_order = false;
                index += 1;
            }
            "--weld" => {
                production.weld_paths = true;
                index += 1;
            }
            "--tcp" => {
                tcp = Some(args.get(index + 1).ok_or("--tcp needs host:port")?.clone());
                index += 2;
            }
            "--cups" => {
                cups = Some(
                    args.get(index + 1)
                        .ok_or("--cups needs a queue name")?
                        .clone(),
                );
                index += 2;
            }
            "--serial" => {
                serial = Some(
                    args.get(index + 1)
                        .ok_or("--serial needs a device path")?
                        .clone(),
                );
                index += 2;
            }
            other => return Err(format!("unknown send option '{other}'")),
        }
    }
    production.sanitize();
    Ok((protocol, production, tcp, cups, serial))
}

fn prepare_and_encode(
    path: &Path,
    requested_protocol: Option<Protocol>,
    production: ProductionSettings,
    units: CutUnits,
) -> Result<(String, Protocol, CutterProfile, CutJob), String> {
    let (_, plan, report, layout, profile) = build_prepared_plan(path, production)?;
    print_plan_summary(&plan, &report, &layout, units);
    let protocol = requested_protocol.unwrap_or(profile.protocol);
    if let Some(requested) = requested_protocol
        && requested != profile.protocol
    {
        eprintln!(
            "note: {} declares {}; --protocol overrides it with {}",
            profile.display_name,
            profile.protocol.label(),
            requested.label()
        );
    }
    let preflight = inspect(
        &plan.job,
        PreflightOptions {
            media: Some(Bounds {
                min_x: 0.0,
                min_y: 0.0,
                max_x: layout.media_width_mm,
                max_y: layout.media_height_mm,
            }),
            ..PreflightOptions::default()
        },
    );
    if preflight.has_errors() {
        for issue in &preflight.issues {
            if issue.severity == cutbear_core::Severity::Error {
                eprintln!("error: {}", issue.message);
            }
        }
        return Err("preflight has blocking errors; nothing was written or sent".to_string());
    }
    let encoded = encode_protocol(protocol, &profile, &plan.job)
        .map_err(|error| format!("could not encode: {error}"))?;
    Ok((encoded, protocol, profile, plan.job))
}

fn cmd_calibrate(output: &Path, units: CutUnits) -> Result<(), String> {
    let job = calibration_pattern(&CAMM1_CM24);
    let encoded = encode_protocol(Protocol::Hpgl, &CAMM1_CM24, &job)
        .map_err(|error| format!("could not encode the calibration pattern: {error}"))?;
    write_protocol_file(output, &encoded)
        .map_err(|error| format!("could not write {}: {error}", output.display()))?;
    let width_mm = job
        .polylines
        .iter()
        .filter_map(|path| cutbear_core::Bounds::from_points(path.points.iter().copied()))
        .fold(None, |best: Option<cutbear_core::Bounds>, bounds| {
            Some(match best {
                None => bounds,
                Some(best) => cutbear_core::Bounds {
                    min_x: best.min_x.min(bounds.min_x),
                    min_y: best.min_y.min(bounds.min_y),
                    max_x: best.max_x.max(bounds.max_x),
                    max_y: best.max_y.max(bounds.max_y),
                },
            })
        });
    println!(
        "Wrote the calibration pattern to {} ({} paths, {}).",
        output.display(),
        job.polylines.len(),
        units.format_pair(
            width_mm.map(|bounds| bounds.width()).unwrap_or(0.0),
            width_mm.map(|bounds| bounds.height()).unwrap_or(0.0)
        )
    );
    println!(
        "Cut it on scrap media, then measure the {} square and the cross \
         centre. Solve the correction with the app or the calibration module \
         and store it with the machine profile; re-cut and measure again.",
        units.format_length(100.0)
    );
    Ok(())
}

fn cmd_materials(units: CutUnits) {
    for preset in MATERIAL_PRESETS {
        println!(
            "{:<18} {} gf, {}, {} pass(es), offset {}, overcut {}{}",
            preset.id,
            preset.force_gf,
            units.format_speed(f32::from(preset.speed_mm_s)),
            preset.passes,
            units.format_length(preset.blade_offset_mm),
            units.format_length(preset.overcut_mm),
            if preset.mirror_horizontal {
                ", mirrored"
            } else {
                ""
            }
        );
        println!("  {}", preset.note);
    }
}

fn build_prepared_plan(
    path: &Path,
    production: ProductionSettings,
) -> Result<
    (
        CanvasDoc,
        CutPlan,
        cutbear_core::ProductionReport,
        CutLayout,
        CutterProfile,
    ),
    String,
> {
    let doc = load_document(path)?;
    let profile = CAMM1_CM24;
    let settings = CutterSettings::new(profile.default_force_gf, profile.default_speed_mm_s);
    // Start from the machine's usable media rather than the artwork bounds,
    // so blade offset and a weeding margin have room to sit around the cut.
    let mut layout = CutLayout::for_document(&doc, profile);
    layout.media_width_mm = profile.max_media_width_mm;
    layout.media_height_mm = profile.max_media_length_mm;
    layout.origin_x_mm = 10.0;
    layout.origin_y_mm = 10.0;
    let selected: Vec<_> = cut_layers(&doc)
        .into_iter()
        .filter(|layer| layer.visible && layer.cuttable)
        .map(|layer| layer.id)
        .collect();
    if selected.is_empty() {
        return Err("the document has no visible vector or SVG layers to cut".to_string());
    }
    let mut plan = build_cut_plan(&doc, &selected, layout, settings)
        .map_err(|error| format!("could not prepare the cut: {error}"))?;
    let report = apply_production(&mut plan.job, production);
    plan.path_count = plan.job.polylines.len();
    plan.cut_length_mm = plan
        .job
        .polylines
        .iter()
        .map(cutbear_core::polyline_length)
        .sum();
    if let Some(bounds) = Bounds::from_polylines(&plan.job.polylines) {
        plan.width_mm = bounds.width();
        plan.height_mm = bounds.height();
    }
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    Ok((doc, plan, report, layout, profile))
}

fn print_plan_summary(
    plan: &CutPlan,
    report: &cutbear_core::ProductionReport,
    layout: &CutLayout,
    units: CutUnits,
) {
    println!(
        "Prepared {} path(s), {}, {} cut length, {} pass(es)",
        plan.path_count,
        units.format_pair(plan.width_mm, plan.height_mm),
        units.format_length(plan.cut_length_mm),
        report.passes
    );
    println!(
        "Media: {}, cleanup removed {} path(s) and {} point(s), {} closed",
        units.format_pair(layout.media_width_mm, layout.media_height_mm),
        report.cleanup.removed_paths,
        report.cleanup.removed_points,
        report.cleanup.closed_paths
    );
    if report.weeding.added_box
        || report.weeding.added_horizontal_split
        || report.weeding.added_vertical_split
    {
        println!(
            "Weeding: box {}, horizontal split {}, vertical split {}",
            report.weeding.added_box,
            report.weeding.added_horizontal_split,
            report.weeding.added_vertical_split
        );
    }
}

fn load_document(path: &Path) -> Result<CanvasDoc, String> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    // Native `.rpsd` projects are exempt from the untrusted-input cap.
    check_import_file(path, "artwork")?;
    match extension.as_str() {
        "rpsd" => load_rpsd_file(path),
        "psd" | "svg" => import_svg_or_psd_with_timeout(path),
        "dxf" => load_dxf(path).map(|imported| {
            for warning in &imported.warnings {
                eprintln!("warning: {warning}");
            }
            imported.doc
        }),
        "pdf" | "ai" => load_pdf(path).map(|imported| {
            for warning in &imported.warnings {
                eprintln!("warning: {warning}");
            }
            imported.doc
        }),
        "eps" | "ps" => load_eps(path).map(|imported| {
            for warning in &imported.warnings {
                eprintln!("warning: {warning}");
            }
            imported.doc
        }),
        _ => load_image_file(path),
    }
}

fn import_svg_or_psd_with_timeout(path: &Path) -> Result<CanvasDoc, String> {
    let program = std::env::current_exe()
        .map_err(|error| format!("failed to find the CutBear executable: {error}"))?;
    import_through_child(&program, path)
}

fn severity_label(severity: cutbear_core::Severity) -> &'static str {
    match severity {
        cutbear_core::Severity::Error => "error",
        cutbear_core::Severity::Warning => "warning",
        cutbear_core::Severity::Info => "info",
    }
}

/// Splits a global `--units` flag out of the argument list.
fn split_units(args: &[String]) -> Result<(CutUnits, Vec<String>), String> {
    let mut units = CutUnits::Millimeters;
    let mut rest = Vec::with_capacity(args.len());
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--units" {
            let value = args.get(index + 1).ok_or("--units needs mm or in")?;
            units = CutUnits::from_key(value)
                .ok_or_else(|| format!("unknown units '{value}'; use mm or in"))?;
            index += 2;
        } else {
            rest.push(args[index].clone());
            index += 1;
        }
    }
    Ok((units, rest))
}

/// Parses a length in the selected units and returns millimetres. An explicit
/// suffix on the value wins over the selected units.
fn parse_length(value: &str, flag: &str, units: CutUnits) -> Result<f32, String> {
    units
        .parse_length(value)
        .ok_or_else(|| format!("{flag} expects a non-negative length in {}", units.label()))
}

fn parse_u8(value: &str, flag: &str) -> Result<u8, String> {
    value
        .parse::<u8>()
        .map_err(|_| format!("{flag} expects a whole number"))
}

fn print_help() {
    println!(
        "CutBear CLI {}\n\
         \n\
         Usage:\n\
           cutbear-cli inspect <file>\n\
           cutbear-cli preflight <file> [--tiny length]\n\
           cutbear-cli encode <file> <output> [options]\n\
           cutbear-cli send <file> (--serial port | --tcp host:port | --cups queue) [options]\n\
           cutbear-cli capture <file> <output.capture> [options]\n\
           cutbear-cli replay <capture> (--serial port | --tcp host:port | --cups queue | --write file)\n\
           cutbear-cli calibrate <output.plt>\n\
           cutbear-cli materials\n\
           cutbear-cli protocols\n\
         \n\
         Global options:\n\
           --units mm|in               units for lengths, speeds, and printed values\n\
         \n\
         Inputs: RPSD, PSD, SVG, PDF, AI, DXF, PNG, JPEG, WebP, GIF, TIFF, BMP, TGA, ICO\n\
         Lengths and printed values use --units (millimetres by default); an\n\
         explicit mm or in suffix on a value overrides it.\n\
         Encode options:\n\
           --protocol hpgl|gpgl|dmpl   override the profile's command dialect\n\
           --material <id>             starting force, speed, blade, and pass values\n\
           --passes <1-10>             number of passes\n\
           --offset <length>           blade pivot offset\n\
           --overcut <length>          overcut past closed-path starts\n\
           --weed-box                  add an outer weeding box\n\
           --weed-margin <length>      space around the artwork\n\
           --weed-split-horizontal     add a horizontal easy-weed split\n\
           --weed-split-vertical       add a vertical easy-weed split\n\
           --no-order                  keep document order instead of inside-out\n\
           --weld                      weld overlapping closed paths into one contour\n\
           --tcp <host:port>           send to a network plotter\n\
           --serial <port>             send to a serial port\n\
           --cups <queue>              send through a local CUPS raw queue\n\
         \n\
         capture records the encoded stream with its profile, dialect, tool and\n\
         serial settings; replay sends those exact bytes without re-encoding.\n\
         \n\
         calibrate writes the ruler, nested-square, and cross test pattern as\n\
         HP-GL; measure the cut and store the correction with the machine.\n\
         \n\
         The CLI is local-only. It never uploads files or contacts a cloud service.",
        env!("CARGO_PKG_VERSION")
    );
}

#[allow(dead_code)]
fn default_output_path(input: &Path, protocol: Protocol) -> PathBuf {
    let mut output = input.to_path_buf();
    let extension = match protocol {
        Protocol::Hpgl => "plt",
        Protocol::Gpgl => "gpgl",
        Protocol::Dmpl => "dmpl",
    };
    output.set_extension(extension);
    output
}
