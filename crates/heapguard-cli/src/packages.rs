//! The packages of an analysis: the selection, their order, and the fingerprints that force
//! cargo to check them again.

use crate::args::CommonArgs;
use cargo_metadata::PackageId;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::VecDeque;
use std::fs;
use std::path::Path;

/// The subdirectory of HeapGuard's target directory that `--mode fast` and `--mode cached` build
/// in ([`AnalysisMode::target_subdir`](crate::AnalysisMode::target_subdir)).
pub(crate) const STD_TARGET_SUBDIR: &str = "std";
/// The subdirectory of HeapGuard's target directory that `--mode deep` builds in.
pub(crate) const DEEP_TARGET_SUBDIR: &str = "deep";
/// The subdirectory of each mode, all of which hold fingerprints of the workspace members.
const TARGET_SUBDIRS: [&str; 2] = [STD_TARGET_SUBDIR, DEEP_TARGET_SUBDIR];

#[derive(Debug, Clone)]
/// One package of an analysis.
pub(crate) struct SelectedPkg {
    /// The name of the package.
    pub(crate) name: String,
    /// Unambiguous Cargo package spec `name@version` so self-referential dev-deps never collide.
    pub(crate) spec: String,
    /// The crate names of the library and binary targets of the package (`-` written as `_`):
    /// the names of the reports and summary caches that a check of the package writes.
    pub(crate) crate_names: Vec<String>,
}

/// The name of the crate of a target or package name, as the compiler writes it: `-` as `_`.
fn crate_name_of(name: &str) -> String {
    name.replace('-', "_")
}

impl SelectedPkg {
    /// A workspace member with the crates of its library and binary targets.
    fn from_package(pkg: &cargo_metadata::Package) -> Self {
        Self {
            name: pkg.name.to_string(),
            spec: pkg.id.repr.clone(),
            crate_names: pkg
                .targets
                .iter()
                .filter(|t| !(t.is_example() || t.is_test() || t.is_bench() || t.is_custom_build()))
                .map(|t| crate_name_of(&t.name))
                .collect(),
        }
    }

    /// True if a check of the package compiles the crate `crate_name`, the crate of a report or
    /// summary cache: a `[lib] name` or a binary of its own may differ from the package name.
    pub(crate) fn produces_crate(&self, crate_name: &str) -> bool {
        self.crate_names.iter().any(|c| c == crate_name)
    }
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
/// next `cargo check` runs the lint on them again.
pub(crate) fn invalidate_package_fingerprints(
    target_dir: &Path,
    profile_dir: &str,
    packages: &[SelectedPkg],
) {
    for sub in TARGET_SUBDIRS {
        let profile_root = target_dir.join(sub).join(profile_dir);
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
                    crate_names: vec![crate_name_of(&name)],
                    name,
                    spec: req.clone(),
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

/// Topologically sort selected workspace packages (dependencies before dependents) so `--mode cached`
/// populates upstream summary caches before analyzing downstream crates!
pub(crate) fn topological_order(
    metadata: &cargo_metadata::Metadata,
    selected: &[SelectedPkg],
) -> Vec<SelectedPkg> {
    let selected_map: FxHashMap<&str, &SelectedPkg> =
        selected.iter().map(|p| (p.name.as_str(), p)).collect();
    let member_ids: FxHashSet<&PackageId> = metadata.workspace_members.iter().collect();
    let mut id_to_pkg: FxHashMap<&PackageId, &SelectedPkg> = FxHashMap::default();

    for pkg in &metadata.packages {
        if member_ids.contains(&pkg.id)
            && let Some(&sel) = selected_map.get(pkg.name.as_str())
        {
            id_to_pkg.insert(&pkg.id, sel);
        }
    }

    let mut in_degree: FxHashMap<&PackageId, usize> = FxHashMap::default();
    let mut dependents: FxHashMap<&PackageId, Vec<&PackageId>> = FxHashMap::default();
    for id in id_to_pkg.keys() {
        in_degree.insert(*id, 0);
        dependents.insert(*id, Vec::new());
    }

    if let Some(resolve) = &metadata.resolve {
        for node in &resolve.nodes {
            if !id_to_pkg.contains_key(&node.id) {
                continue;
            }
            for dep in &node.dependencies {
                if id_to_pkg.contains_key(dep) && dep != &node.id {
                    dependents.entry(dep).or_default().push(&node.id);
                    *in_degree.entry(&node.id).or_insert(0) += 1;
                }
            }
        }
    }

    let mut ready: Vec<&PackageId> = in_degree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(&id, _)| id)
        .collect();
    ready.sort_by(|a, b| id_to_pkg[a].name.cmp(&id_to_pkg[b].name));
    let mut queue: VecDeque<&PackageId> = ready.into();
    let mut result = Vec::new();
    while let Some(id) = queue.pop_front() {
        result.push(id_to_pkg[id].clone());
        if let Some(deps) = dependents.get(id) {
            for &next in deps {
                let d = in_degree.get_mut(next).unwrap();
                *d = d.saturating_sub(1);
                if *d == 0 {
                    queue.push_back(next);
                }
            }
        }
    }

    for sel in selected {
        if !result.iter().any(|p| p.name == sel.name) {
            result.push(sel.clone());
        }
    }
    result
}
