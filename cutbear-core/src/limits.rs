//! Import boundary limits.
//!
//! Imported artwork is the largest untrusted-input surface in CutBear. A
//! format parser runs on data that may come from a download, a messaging app,
//! or a shared folder, so a single huge file must not consume the process's
//! memory before its contents are even understood. These checks run before a
//! file is read and before an in-memory buffer is parsed.

use std::path::Path;

/// Largest file, or in-memory buffer, accepted by an importer: 64 MiB.
///
/// This is generous for cutter artwork and small enough that a malformed or
/// hostile file cannot be used to exhaust memory on a shop laptop.
pub const MAX_IMPORT_BYTES: u64 = 64 * 1024 * 1024;

/// Largest number of separate paths accepted from one import: 50,000.
///
/// This keeps a small file with an enormous number of entities from turning
/// into an equally enormous cut plan after parsing.
pub const MAX_IMPORT_PATHS: usize = 50_000;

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

/// Checks the size of a file before an importer reads it.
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

/// Checks the number of paths an importer has collected.
pub fn check_import_path_count(count: usize, format: &str) -> Result<(), String> {
    if count > MAX_IMPORT_PATHS {
        return Err(format!(
            "the {format} file has {count} paths, above the {MAX_IMPORT_PATHS} path import limit"
        ));
    }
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
    fn oversized_path_lists_are_refused_before_building_a_document() {
        let error = check_import_path_count(MAX_IMPORT_PATHS + 1, "DXF")
            .expect_err("the path list is too long");

        assert!(error.contains("path import limit"), "{error}");
        assert!(check_import_path_count(MAX_IMPORT_PATHS, "DXF").is_ok());
    }
}
