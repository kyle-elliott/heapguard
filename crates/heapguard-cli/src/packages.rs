//! The packages of an analysis: the selection, the kinds of their targets that the lint cannot
//! tell apart, and the fingerprints that force cargo to check them again.

use crate::args::CommonArgs;
use cargo_metadata::PackageId;
use heapguard_report::TargetKind;
use rustc_hash::{FxHashMap, FxHashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// The subdirectory of HeapGuard's target directory that `--mode fast` builds in
/// ([`AnalysisMode::target_subdir`](crate::AnalysisMode::target_subdir)).
pub(crate) const STD_TARGET_SUBDIR: &str = "std";
/// The subdirectory of HeapGuard's target directory that `--mode cached` builds in: the driver
/// compiles every crate there, and each dependency keeps its summaries beside its artifacts.
pub(crate) const CACHED_TARGET_SUBDIR: &str = "cached";
/// The subdirectory of HeapGuard's target directory that `--mode deep` builds in.
pub(crate) const DEEP_TARGET_SUBDIR: &str = "deep";
/// The subdirectory of each mode, all of which hold fingerprints of the workspace members.
const TARGET_SUBDIRS: [&str; 3] = [STD_TARGET_SUBDIR, CACHED_TARGET_SUBDIR, DEEP_TARGET_SUBDIR];

#[derive(Debug, Clone)]
/// One package of an analysis.
pub(crate) struct SelectedPkg {
    /// The name of the package.
    pub(crate) name: String,
    /// Unambiguous Cargo package spec `name@version` so self-referential dev-deps never collide.
    pub(crate) spec: String,
    /// The package has a library or a binary target, of which a check of its library and binaries
    /// writes a report.
    pub(crate) has_lib_or_bin: bool,
}

/// The name of the crate of a target or package name, as the compiler writes it: `-` as `_`.
fn crate_name_of(name: &str) -> String {
    name.replace('-', "_")
}

impl SelectedPkg {
    /// A workspace member.
    fn from_package(pkg: &cargo_metadata::Package) -> Self {
        Self {
            name: pkg.name.to_string(),
            spec: pkg.id.repr.clone(),
            has_lib_or_bin: pkg
                .targets
                .iter()
                .any(|t| !(t.is_example() || t.is_test() || t.is_bench() || t.is_custom_build())),
        }
    }
}

/// The kind of each example and bench of the workspace members, by the canonical path of the root
/// file of its crate: the lint cannot tell an example from a binary, or a bench from an
/// integration test, by what Cargo tells their compilations.
pub(crate) fn example_and_bench_kinds(
    metadata: &cargo_metadata::Metadata,
) -> FxHashMap<PathBuf, TargetKind> {
    metadata
        .workspace_packages()
        .into_iter()
        .flat_map(|pkg| &pkg.targets)
        .filter_map(|t| {
            let kind = if t.is_example() {
                TargetKind::Example
            } else if t.is_bench() {
                TargetKind::Bench
            } else {
                return None;
            };
            let root = t.src_path.as_std_path();
            Some((
                fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()),
                kind,
            ))
        })
        .collect()
}

/// True if `entry_name`, a directory of `.fingerprint`, belongs to the package `pkg_name`. Cargo
/// names it `<package>-<hash>` after the package (with `-` or `_`), not after its crates.
fn is_fingerprint_of(entry_name: &str, pkg_name: &str) -> bool {
    entry_name.as_bytes().get(pkg_name.len()) == Some(&b'-')
        && pkg_name
            .bytes()
            .zip(entry_name.bytes())
            .all(|(p, e)| p == e || (p == b'-' && e == b'_'))
}

/// Removes the fingerprints of `packages` in the target subdirectory of every mode, so that the
/// next `cargo check` runs the lint on them again: in the profile directory of the host, and in
/// that of each target that Cargo built for (`<target>/<profile>`, of `--target` or of a
/// `build.target` of the Cargo configuration).
pub(crate) fn invalidate_package_fingerprints(
    target_dir: &Path,
    profile_dir: &str,
    packages: &[SelectedPkg],
) {
    for sub in TARGET_SUBDIRS {
        let mode_dir = target_dir.join(sub);
        let Ok(entries) = fs::read_dir(&mode_dir) else {
            continue;
        };
        let target_profile_roots = entries
            .flatten()
            .map(|entry| entry.path().join(profile_dir))
            .filter(|root| root.is_dir());
        for profile_root in std::iter::once(mode_dir.join(profile_dir)).chain(target_profile_roots)
        {
            invalidate_in_profile_dir(&profile_root, packages);
        }
    }
}

/// Removes the fingerprints of `packages` in the profile directory `profile_root` of one target.
fn invalidate_in_profile_dir(profile_root: &Path, packages: &[SelectedPkg]) {
    // Legacy Cargo layout: <profile>/.fingerprint/<pkg>-*
    let fp_dir = profile_root.join(".fingerprint");
    if let Ok(entries) = fs::read_dir(&fp_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if packages
                .iter()
                .any(|p| is_fingerprint_of(&name_str, &p.name))
            {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
    // Modern Cargo build-dir layout: <profile>/build/<pkg>/
    let build_dir = profile_root.join("build");
    for pkg in packages {
        let pkg_dir = build_dir.join(&pkg.name);
        if pkg_dir.exists() {
            let _ = fs::remove_dir_all(&pkg_dir);
        }
        if pkg.name.contains('-') {
            let u_dir = build_dir.join(crate_name_of(&pkg.name));
            if u_dir.exists() {
                let _ = fs::remove_dir_all(&u_dir);
            }
        }
    }
}

/// The packages of `--package`, else every workspace member.
pub(crate) fn select_packages(
    metadata: &cargo_metadata::Metadata,
    common: &CommonArgs,
) -> Vec<SelectedPkg> {
    let member_ids: FxHashSet<&PackageId> = metadata.workspace_members.iter().collect();
    if !common.packages.is_empty() {
        let mut out = Vec::new();
        for req in &common.packages {
            if let Some(pkg) = metadata
                .packages
                .iter()
                .find(|p| member_ids.contains(&p.id) && p.name.as_str() == req.as_str())
            {
                out.push(SelectedPkg::from_package(pkg));
            } else {
                let name = req.split('@').next().unwrap_or(req).to_owned();
                out.push(SelectedPkg {
                    name,
                    spec: req.clone(),
                    has_lib_or_bin: true,
                });
            }
        }
        return out;
    }
    workspace_members(metadata)
}

/// Every workspace member, by name.
pub(crate) fn workspace_members(metadata: &cargo_metadata::Metadata) -> Vec<SelectedPkg> {
    let mut pkgs: Vec<SelectedPkg> = metadata
        .workspace_packages()
        .into_iter()
        .map(SelectedPkg::from_package)
        .collect();
    pkgs.sort_by(|a, b| a.name.cmp(&b.name));
    pkgs
}
