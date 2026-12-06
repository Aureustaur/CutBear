//! Standalone CutBear desktop entrypoint.

mod app;
mod autosave;
mod design_tools;
mod print_endpoint;
mod queue_store;
mod recent;
mod spool_watch;
mod ui_store;

use std::ffi::OsStr;
use std::path::PathBuf;

use app::CutBearApp;

fn main() -> eframe::Result {
    let mut worker_args = std::env::args_os().skip(1);
    if worker_args.next().as_deref() == Some(OsStr::new(cutbear_core::IMPORT_WORKER_ARG)) {
        let Some(input) = worker_args.next() else {
            eprintln!("cutbear: the import worker needs an input path");
            std::process::exit(1);
        };
        let Some(output) = worker_args.next() else {
            eprintln!("cutbear: the import worker needs an output path");
            std::process::exit(1);
        };
        if let Err(error) =
            cutbear_core::convert_import_to_rpsd(&PathBuf::from(input), &PathBuf::from(output))
        {
            eprintln!("cutbear: {error}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let mut initial_files = Vec::new();
    for arg in std::env::args_os().skip(1) {
        let Some(arg) = arg.to_str() else { continue };
        match arg {
            "-h" | "--help" => {
                println!(
                    "CutBear {}\n\nUsage: cutbear [FILE...]\n\nOpens ImageBear RPSD/PSD projects, SVG, PDF, DXF, EPS, or images.\n\nA local print endpoint runs at ipp://127.0.0.1:8631/printers/cutbear; set CUTBEAR_IPP_ADDR to change it.",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(());
            }
            "-V" | "--version" => {
                println!("CutBear {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--about" => {
                for (label, value) in cutbear_ui::about_facts(false) {
                    println!("{label}: {value}");
                }
                return Ok(());
            }
            _ if arg.starts_with('-') => {}
            _ => {
                let path = PathBuf::from(arg);
                if path.is_file() {
                    initial_files.push(path);
                }
            }
        }
    }

    let viewport = egui::ViewportBuilder::default()
        .with_title("CutBear")
        .with_inner_size([app::WINDOW_DEFAULT_WIDTH, app::WINDOW_DEFAULT_HEIGHT])
        // Low enough for a 1024 x 600 laptop panel, where the app then opens
        // the window at the screen's own size.
        .with_min_inner_size([860.0, 560.0]);

    eframe::run_native(
        "CutBear",
        eframe::NativeOptions {
            viewport,
            ..Default::default()
        },
        Box::new(move |cc| Ok(Box::new(CutBearApp::new(cc, initial_files)))),
    )
}
