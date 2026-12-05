//! Standalone CutBear desktop entrypoint.

mod app;
mod autosave;
mod design_tools;
mod queue_store;

use std::path::PathBuf;

use app::CutBearApp;

fn main() -> eframe::Result {
    let mut initial_files = Vec::new();
    for arg in std::env::args_os().skip(1) {
        let Some(arg) = arg.to_str() else { continue };
        match arg {
            "-h" | "--help" => {
                println!(
                    "CutBear {}\n\nUsage: cutbear [FILE...]\n\nOpens ImageBear RPSD/PSD projects, SVG, PDF, DXF, EPS, or images.",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(());
            }
            "-V" | "--version" => {
                println!("CutBear {}", env!("CARGO_PKG_VERSION"));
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
        .with_inner_size([1500.0, 950.0])
        .with_min_inner_size([1000.0, 680.0]);

    eframe::run_native(
        "CutBear",
        eframe::NativeOptions {
            viewport,
            ..Default::default()
        },
        Box::new(move |cc| Ok(Box::new(CutBearApp::new(cc, initial_files)))),
    )
}
