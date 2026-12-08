//! Stamps the About section with the commit and time this build was made.

use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    println!("cargo:rerun-if-env-changed=CUTBEAR_GIT_COMMIT");
    // The standalone app recompiles when its own sources change but this
    // library may not, which would leave the About window's build stamp
    // behind the executable. Watch the sibling packages when this checkout
    // has them, so a local build always describes the binary it is linked
    // into. A vendored copy without those paths simply skips them.
    for path in [
        "../cutbear-app/src",
        "../cutbear-core/src",
        "../cutbear-plotter/src",
        "../cutbear-cli/src",
        "../Cargo.toml",
        "../Cargo.lock",
    ] {
        if std::path::Path::new(path).exists() {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let commit = git_commit(env!("CARGO_MANIFEST_DIR"));
    let epoch = build_epoch();
    let out = std::env::var("OUT_DIR").expect("cargo sets OUT_DIR for build scripts");
    let path = format!("{out}/build_info.rs");
    let contents = format!(
        "pub(crate) const GIT_COMMIT: &str = {commit:?};\n\
         pub(crate) const BUILD_EPOCH: u64 = {epoch};\n"
    );
    if std::fs::read_to_string(&path).ok().as_deref() != Some(contents.as_str()) {
        std::fs::write(&path, contents).expect("write build info");
    }
    // A changing output makes cargo rebuild this crate, so the file included
    // by the crate always matches the build that is being linked.
    println!("cargo:rustc-env=CUTBEAR_BUILD_STAMP={commit}@{epoch}");
}

/// The commit being built, marked `-dirty` when tracked files have local
/// edits, or `unknown` for a source archive with no `.git`.
fn git_commit(dir: &str) -> String {
    if let Some(commit) = std::env::var_os("CUTBEAR_GIT_COMMIT") {
        return commit.to_string_lossy().into_owned();
    }
    let Some(commit) = git(&["rev-parse", "--short", "HEAD"], dir) else {
        return "unknown".to_string();
    };
    // A new commit must rebuild so the About section keeps up.
    if let Some(git_dir) = git(&["rev-parse", "--absolute-git-dir"], dir) {
        let git_dir = git_dir.trim();
        watch(&format!("{git_dir}/HEAD"));
        if let Some(reference) = git(&["symbolic-ref", "-q", "HEAD"], dir) {
            watch(&format!("{git_dir}/{}", reference.trim()));
        }
    }
    let dirty = git(&["status", "--porcelain", "--untracked-files=no"], dir)
        .is_some_and(|status| !status.trim().is_empty());
    let commit = commit.trim();
    if dirty {
        format!("{commit}-dirty")
    } else {
        commit.to_string()
    }
}

fn watch(path: &str) {
    println!("cargo:rerun-if-changed={path}");
}

fn git(args: &[&str], dir: &str) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Seconds since the Unix epoch; `SOURCE_DATE_EPOCH` keeps packaged builds
/// reproducible.
fn build_epoch() -> u64 {
    std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_secs())
                .unwrap_or(0)
        })
}
