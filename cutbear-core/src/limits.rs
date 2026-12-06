//! Import boundary limits.
//!
//! Imported artwork is the largest untrusted-input surface in CutBear. A
//! format parser runs on data that may come from a download, a messaging app,
//! or a shared folder, so a single huge file must not consume the process's
//! memory before its contents are even understood. Size checks run before a
//! file is read or an in-memory buffer is parsed; path and per-path point
//! checks run while the geometry is collected, before the extra path or
//! point is inserted.

use std::path::Path;
use std::time::{Duration, Instant};

/// Longest a single parser may run before it is stopped: 20 seconds.
pub const IMPORT_TIMEOUT: Duration = Duration::from_secs(20);

/// Largest file, or in-memory buffer, accepted by an importer: 64 MiB.
///
/// This is generous for cutter artwork and small enough that a malformed or
/// hostile file cannot be used to exhaust memory on a shop laptop.
pub const MAX_IMPORT_BYTES: u64 = 64 * 1024 * 1024;

/// Largest number of separate paths accepted from one import: 50,000.
///
/// This keeps a small file with an enormous number of entities from turning
/// into an equally enormous cut plan while it is being parsed.
pub const MAX_IMPORT_PATHS: usize = 50_000;

/// Largest number of points accepted from one import: 2,000,000.
///
/// The path and per-path caps still allow 50,000 paths of 250,000 points each,
/// which would exhaust memory long before it cut anything. This total is the
/// real ceiling on the geometry one untrusted file may produce.
pub const MAX_IMPORT_POINTS: usize = 2_000_000;

/// Largest number of points accepted in one imported path: 250,000.
///
/// A single DXF spline or polyline can otherwise expand into millions of
/// points before the path-count limit sees it. The declared vertex counts
/// and the accumulated points are both capped before the path is built.
pub const MAX_IMPORT_POINTS_PER_PATH: usize = 250_000;

/// Whether `path` is CutBear's own layered project format.
///
/// A native project is not imported artwork: it is read by the project
/// loader, has its own recovery path, and may legitimately be larger than an
/// external SVG or PDF. The untrusted-input cap must not apply to it.
pub fn is_native_project_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("rpsd"))
}

/// Checks a file before an importer reads it, exempting native projects.
///
/// This is the boundary the app and CLI use for Open and Add Artwork. A
/// native `.rpsd` project is not imported artwork and is left to its own
/// loader without this cap.
pub fn check_import_file(path: &Path, format: &str) -> Result<(), String> {
    if is_native_project_path(path) {
        return Ok(());
    }
    check_import_size(path, format)
}

/// Checks the size of an imported file before its importer reads it.
///
/// `format` names the importer in the error, such as `DXF` or `SVG`.
pub fn check_import_size(path: &Path, format: &str) -> Result<(), String> {
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("failed to inspect the {format} file: {error}"))?;
    if metadata.len() > MAX_IMPORT_BYTES {
        return Err(format!(
            "the {format} file is {} MiB, above the {} MiB import limit",
            metadata.len() / (1024 * 1024),
            MAX_IMPORT_BYTES / (1024 * 1024)
        ));
    }
    Ok(())
}

/// The error for an importer that reached the path ceiling while collecting.
pub fn import_path_limit_error(format: &str) -> String {
    format!(
        "the {format} file has more than {MAX_IMPORT_PATHS} paths, above the {MAX_IMPORT_PATHS} path import limit"
    )
}

/// The error for an import that reached the total point ceiling.
pub fn import_point_limit_error(format: &str) -> String {
    format!(
        "the {format} file has more than {MAX_IMPORT_POINTS} points, above the {MAX_IMPORT_POINTS} point import limit"
    )
}

/// Refuses an import whose geometry passed the total point ceiling.
pub fn check_import_points(count: usize, format: &str) -> Result<(), String> {
    if count > MAX_IMPORT_POINTS {
        return Err(import_point_limit_error(format));
    }
    Ok(())
}

/// The error for one path that reached the point ceiling while collecting.
pub fn import_path_point_limit_error(format: &str) -> String {
    format!(
        "the {format} path has more than {MAX_IMPORT_POINTS_PER_PATH} points, above the {MAX_IMPORT_POINTS_PER_PATH} point per path import limit"
    )
}

/// Refuses a path with more points than the per-path ceiling.
pub fn check_import_path_points(count: usize, format: &str) -> Result<(), String> {
    if count > MAX_IMPORT_POINTS_PER_PATH {
        return Err(import_path_point_limit_error(format));
    }
    Ok(())
}

/// A cooperative deadline for a synchronous format parser.
///
/// Parsers call [`ImportTimer::check`] between chunks of work. A parser
/// cannot be preempted, so this bounds its wall-clock time without spawning
/// a thread that would keep running after a timeout.
pub struct ImportTimer {
    format: &'static str,
    started: Instant,
    timeout: Duration,
}

impl ImportTimer {
    pub fn new(format: &'static str) -> Self {
        Self::with_timeout(format, IMPORT_TIMEOUT)
    }

    pub fn with_timeout(format: &'static str, timeout: Duration) -> Self {
        Self {
            format,
            started: Instant::now(),
            timeout,
        }
    }

    pub fn check(&self) -> Result<(), String> {
        if self.timeout.is_zero() || self.started.elapsed() > self.timeout {
            return Err(format!(
                "the {} import took longer than {} s",
                self.format,
                self.timeout.as_secs()
            ));
        }
        Ok(())
    }
}

/// Adds one collected path, refusing it before the vector grows past the cap.
pub fn push_import_path<T>(paths: &mut Vec<T>, path: T, format: &str) -> Result<(), String> {
    if paths.len() >= MAX_IMPORT_PATHS {
        return Err(import_path_limit_error(format));
    }
    paths.push(path);
    Ok(())
}

/// Checks the length of a buffer before an importer parses it.
pub fn check_import_byte_len(len: usize, format: &str) -> Result<(), String> {
    if len as u64 > MAX_IMPORT_BYTES {
        return Err(format!(
            "the {format} data is {} MiB, above the {} MiB import limit",
            len as u64 / (1024 * 1024),
            MAX_IMPORT_BYTES / (1024 * 1024)
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_files_are_refused_before_reading() {
        let path =
            std::env::temp_dir().join(format!("cutbear-import-limit-{}.dxf", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the sparse file");
        file.set_len(MAX_IMPORT_BYTES + 1)
            .expect("make the file too large");

        let error = check_import_size(&path, "DXF").expect_err("the file is too large");

        assert!(error.contains("import limit"), "{error}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn oversized_buffers_are_refused_before_parsing() {
        let error = check_import_byte_len(MAX_IMPORT_BYTES as usize + 1, "PDF")
            .expect_err("the buffer is too large");

        assert!(error.contains("import limit"), "{error}");
        assert!(check_import_byte_len(MAX_IMPORT_BYTES as usize, "PDF").is_ok());
    }

    #[test]
    fn native_projects_are_distinct_from_imported_formats() {
        assert!(is_native_project_path(Path::new("shop-sign.rpsd")));
        assert!(is_native_project_path(Path::new("SHOP-SIGN.RPSD")));
        assert!(!is_native_project_path(Path::new("shop-sign.svg")));
        assert!(!is_native_project_path(Path::new("shop-sign.psd")));
    }

    #[test]
    fn an_expired_import_timer_is_an_error() {
        let timer = ImportTimer::with_timeout("DXF", Duration::ZERO);

        let error = timer.check().expect_err("the deadline has passed");

        assert!(error.contains("longer than"), "{error}");
    }

    #[test]
    fn native_projects_skip_the_import_file_limit() {
        let path = std::env::temp_dir().join(format!("cutbear-native-{}.rpsd", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the sparse project");
        file.set_len(MAX_IMPORT_BYTES + 1)
            .expect("make the project too large for an import");

        assert!(check_import_file(&path, "artwork").is_ok());
        assert!(check_import_file(&path.with_extension("svg"), "artwork").is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn path_point_lists_stop_before_the_extra_point_is_added() {
        assert!(check_import_path_points(MAX_IMPORT_POINTS_PER_PATH, "DXF").is_ok());

        let error = check_import_path_points(MAX_IMPORT_POINTS_PER_PATH + 1, "DXF")
            .expect_err("the point list is at its limit");

        assert!(error.contains("point per path import limit"), "{error}");
    }

    #[test]
    fn total_point_lists_stop_at_the_overall_ceiling() {
        assert!(check_import_points(MAX_IMPORT_POINTS, "SVG").is_ok());

        let error = check_import_points(MAX_IMPORT_POINTS + 1, "SVG")
            .expect_err("the total point list is at its limit");

        assert!(error.contains("point import limit"), "{error}");
    }

    #[test]
    fn path_lists_stop_before_the_extra_path_is_added() {
        let mut paths = vec![(); MAX_IMPORT_PATHS];

        let error =
            push_import_path(&mut paths, (), "DXF").expect_err("the path list is at its limit");

        assert!(error.contains("path import limit"), "{error}");
        assert_eq!(paths.len(), MAX_IMPORT_PATHS);
    }
}
