//! Killable SVG and PSD import workers.
//!
//! The SVG and PSD loaders are synchronous library calls with no timeout
//! hook. A thread cannot be cancelled, so a timed-out parser would keep
//! running and consuming memory after the app had given up. Instead these
//! formats run in a child CutBear process and are converted to the native
//! RPSD format there. On timeout the parent kills and reaps the child, so no
//! unbounded worker is left behind.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use editor_core::{CanvasDoc, load_psd_file, load_rpsd_file, open_svg_file, save_rpsd_file};

use crate::limits::{IMPORT_TIMEOUT, check_import_file};

/// Hidden argument the app and CLI use to run the conversion worker.
pub const IMPORT_WORKER_ARG: &str = "--cutbear-import-worker";

static NEXT_WORKER_FILE: AtomicU64 = AtomicU64::new(1);

fn format_label(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("svg") => "SVG",
        Some("psd") => "PSD",
        _ => "artwork",
    }
}

/// Converts an SVG or PSD file to a native RPSD file. Runs in the child.
pub fn convert_import_to_rpsd(input: &Path, output: &Path) -> Result<(), String> {
    check_import_file(input, "artwork")?;
    let extension = input
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let doc = match extension.as_str() {
        "svg" => open_svg_file(input)?,
        "psd" => load_psd_file(input)?,
        other => {
            return Err(format!(
                "{other} is not an SVG or PSD file for the import worker"
            ));
        }
    };
    save_rpsd_file(&doc, output)
}

/// Imports SVG or PSD through a child process with a hard deadline.
///
/// `program` is the current CutBear executable. The child writes a native
/// RPSD file, which the parent loads after the child exits successfully.
pub fn import_through_child(program: &Path, input: &Path) -> Result<CanvasDoc, String> {
    check_import_file(input, "artwork")?;
    let format = format_label(input);
    let output = std::env::temp_dir().join(format!(
        "cutbear-{}-worker-{}-{}.rpsd",
        format.to_ascii_lowercase(),
        std::process::id(),
        NEXT_WORKER_FILE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut child = Command::new(program)
        .arg(IMPORT_WORKER_ARG)
        .arg(input)
        .arg(&output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("failed to start the {format} import worker: {error}"))?;

    let status = match wait_for_child(&mut child, IMPORT_TIMEOUT) {
        Ok(status) => status,
        Err(error) => {
            let _ = std::fs::remove_file(&output);
            return Err(error);
        }
    };
    if !status.success() {
        let _ = std::fs::remove_file(&output);
        // The worker's reason is worth more than its exit code alone, so it
        // travels back in the message the Open dialog shows.
        let mut detail = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut detail);
        }
        let detail = detail.trim();
        return Err(match status.code() {
            Some(code) if detail.is_empty() => {
                format!("the {format} import worker exited with status {code}")
            }
            Some(code) => format!("the {format} import worker exited with status {code}: {detail}"),
            None => format!("the {format} import worker ended abnormally"),
        });
    }
    if !output.is_file() {
        return Err(format!(
            "the {format} import worker did not write its converted project"
        ));
    }

    let doc = load_rpsd_file(&output);
    let _ = std::fs::remove_file(&output);
    doc
}

fn wait_for_child(child: &mut Child, timeout: Duration) -> Result<ExitStatus, String> {
    let started = Instant::now();
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("failed to check the import worker: {error}"))?
        {
            return Ok(status);
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "the import worker took longer than {} s and was stopped",
                timeout.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worker_converts_svg_to_rpsd() {
        let dir =
            std::env::temp_dir().join(format!("cutbear-worker-convert-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the work directory");
        let input = dir.join("artwork.svg");
        let output = dir.join("artwork.rpsd");
        std::fs::write(
            &input,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><path d="M0 0 L10 0 L10 10 Z"/></svg>"#,
        )
        .expect("write the SVG");

        convert_import_to_rpsd(&input, &output).expect("convert the SVG");
        let doc = load_rpsd_file(&output).expect("load the converted project");

        assert!(doc.width > 0 && doc.height > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_worker_reports_its_stderr() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "cutbear-worker-fail-{}-{}",
            std::process::id(),
            NEXT_WORKER_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the work directory");
        let program = dir.join("worker.sh");
        std::fs::write(
            &program,
            "#!/bin/sh\necho 'the parser said no' >&2\nexit 7\n",
        )
        .expect("write the worker");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
            .expect("make the worker executable");
        let input = dir.join("artwork.svg");
        std::fs::write(&input, "<svg/>").expect("write the input");

        // A concurrent fork can inherit this just-written file for a moment,
        // which Linux reports as ETXTBSY. Retry that, not a real failure.
        let mut error = String::new();
        for _ in 0..5 {
            match import_through_child(&program, &input) {
                Ok(_) => panic!("the worker should fail"),
                Err(candidate) => error = candidate,
            }
            if !error.contains("Text file busy") {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        assert!(error.contains("status 7"), "{error}");
        assert!(error.contains("the parser said no"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_timed_out_child_is_killed_and_reaped() {
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("sleep 5")
            .spawn()
            .expect("start the sleeping child");

        let error = wait_for_child(&mut child, Duration::from_millis(20))
            .expect_err("the child exceeds its deadline");

        assert!(error.contains("longer than"), "{error}");
        assert!(
            child.try_wait().expect("check the child").is_some(),
            "the child was reaped"
        );
    }
}
