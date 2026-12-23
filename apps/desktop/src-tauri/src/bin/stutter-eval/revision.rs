//! Which code produced a run's predictions.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DetectorRevision {
    /// `git rev-parse HEAD` of this repository.
    pub(crate) commit: String,
    /// Uncommitted changes were present, so `commit` alone does not identify the code.
    pub(crate) dirty: bool,
    /// SHA-256 of `.coding-tooling.source-deps.json` (exact capability-source revisions).
    pub(crate) source_pins_sha256: Option<String>,
    /// Whether exact local sources were active (`.cargo/config.toml` present).
    pub(crate) source_mode: bool,
    /// SHA-256 of the effective `Cargo.lock` the detector was built with.
    pub(crate) lockfile_sha256: Option<String>,
    /// The sibling checkouts actually compiled in source mode, with their HEAD and local changes.
    pub(crate) capability_sources: Vec<SourceCheckout>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourceCheckout {
    pub(crate) name: String,
    pub(crate) commit: String,
    pub(crate) dirty: bool,
}

/// Identifies the code that produced the predictions: the repository commit, whether it had
/// uncommitted changes, and the exact capability-source pins in use.
pub(crate) fn detector_revision() -> Option<DetectorRevision> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    let commit = git(&["rev-parse", "HEAD"])?;
    // Untracked (not ignored) files count: Cargo compiles e.g. an untracked build.rs. Source mode
    // rewrites Cargo.lock; the pins it reflects are recorded separately below.
    let dirty = git(&[
        "status",
        "--porcelain",
        "--untracked-files=normal",
        "--",
        ".",
        ":(exclude)apps/desktop/src-tauri/Cargo.lock",
    ])
    .map(|status| !status.is_empty())
    .unwrap_or(true);
    let source_pins_sha256 = std::fs::read(root.join(".coding-tooling.source-deps.json"))
        .ok()
        .map(|bytes| {
            Sha256::digest(bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        });
    let cargo_config = std::fs::read_to_string(root.join(".cargo/config.toml")).ok();
    // The lockfile actually used for this build: source mode or `cargo update` can change resolved
    // dependencies without changing any commit.
    let lockfile_sha256 = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.lock"))
        .ok()
        .map(|bytes| {
            Sha256::digest(bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        });
    Some(DetectorRevision {
        commit,
        dirty,
        source_pins_sha256,
        source_mode: cargo_config.is_some(),
        lockfile_sha256,
        capability_sources: cargo_config
            .as_deref()
            .map(compiled_source_checkouts)
            .unwrap_or_default(),
    })
}

/// Records HEAD and local changes of every sibling checkout the source-mode patches point at, so
/// edits to those sources after activation are visible in the report.
fn compiled_source_checkouts(cargo_config: &str) -> Vec<SourceCheckout> {
    let git = |dir: &str, args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    let mut checkouts = BTreeMap::new();
    for path in cargo_config.lines().filter_map(|line| {
        let start = line.find("path = \"")? + "path = \"".len();
        let end = line[start..].find('"')? + start;
        Some(&line[start..end])
    }) {
        let Some(top) = git(path, &["rev-parse", "--show-toplevel"]) else {
            continue;
        };
        if checkouts.contains_key(&top) {
            continue;
        }
        let commit = git(&top, &["rev-parse", "HEAD"]).unwrap_or_default();
        let dirty = git(&top, &["status", "--porcelain", "--untracked-files=normal"])
            .map(|status| !status.is_empty())
            .unwrap_or(true);
        checkouts.insert(top, (commit, dirty));
    }
    checkouts
        .into_iter()
        .map(|(top, (commit, dirty))| SourceCheckout {
            name: Path::new(&top)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or(top),
            commit,
            dirty,
        })
        .collect()
}
