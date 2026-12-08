//! The analysis of a workspace: the `cargo check` runs of the lint in each mode, the summary
//! caches between them, and the reports that they write.

use crate::AnalysisMode;
use crate::args::CommonArgs;
use crate::packages::{
    SelectedPkg, invalidate_package_fingerprints, select_packages, topological_order,
    workspace_members,
};
use crate::runtime::{RuntimeEnv, discover_runtime};
use anyhow::{Context, Result, bail};
use cargo_metadata::MetadataCommand;
use heapguard_report::{CrateReport, CrateSummaryCache, WorkspaceChaIndex, WorkspaceReport};
use rustc_hash::FxHashSet;
use std::env;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub(crate) fn execute_analysis(
    common: &CommonArgs,
    quiet_compiler: bool,
) -> Result<WorkspaceReport> {
    let rt = discover_runtime(common)?;
    let mode = common.resolved_mode();

    let mut meta_cmd = MetadataCommand::new();
    if let Some(mp) = &common.manifest_path {
        meta_cmd.manifest_path(mp);
    }
    if common.all_features {
        meta_cmd.features(cargo_metadata::CargoOpt::AllFeatures);
    } else {
        if common.no_default_features {
            meta_cmd.features(cargo_metadata::CargoOpt::NoDefaultFeatures);
        }
        if !common.features.is_empty() {
            meta_cmd.features(cargo_metadata::CargoOpt::SomeFeatures(
                common.features.clone(),
            ));
        }
    }
    let metadata = meta_cmd.exec().context("failed to run `cargo metadata`")?;

    let default_target_dir;
    let target_dir: &Path = if let Some(dir) = &common.target_dir {
        dir.as_path()
    } else {
        default_target_dir = metadata.target_directory.as_std_path().join("heapguard");
        default_target_dir.as_path()
    };
    let report_dir = target_dir.join("reports");
    let cache_dir = target_dir.join("cache");

    // Clear stale reports from previous runs so the returned WorkspaceReport only includes this run
    if report_dir.exists() {
        let _ = fs::remove_dir_all(&report_dir);
    }
    fs::create_dir_all(&report_dir)?;
    if (common.closed_world || matches!(mode, AnalysisMode::Cached | AnalysisMode::Deep))
        && cache_dir.exists()
    {
        let _ = fs::remove_dir_all(&cache_dir);
    }
    fs::create_dir_all(&cache_dir)?;

    let selected = select_packages(&metadata, common);

    // Invalidate the fingerprints of every workspace member (not only the selected packages) so
    // Cargo re-invokes `dylint-driver` on each member the run compiles, the members it compiles as
    // dependencies included: `reports/` was cleared, and a fresh member would write no report.
    // Third-party dependencies stay cached.
    invalidate_package_fingerprints(target_dir, &workspace_members(&metadata));

    let pass1_quiet = quiet_compiler || common.closed_world;
    match mode {
        AnalysisMode::Cached => {
            let ordered = topological_order(&metadata, &selected);
            for pkg in &ordered {
                run_cargo_check(
                    &CheckSession {
                        rt: &rt,
                        common,
                        target_dir,
                        report_dir: &report_dir,
                    },
                    &CheckPass {
                        cache_dir: Some(&cache_dir),
                        cha_index_path: None,
                        packages: &[pkg.spec.as_str()],
                        deep_mir: false,
                        quiet_compiler: pass1_quiet,
                    },
                )?;
            }
        }
        AnalysisMode::Fast => {
            let pkg_refs: Vec<&str> = selected.iter().map(|p| p.spec.as_str()).collect();
            let pass1_cache = if common.closed_world {
                Some(cache_dir.as_path())
            } else {
                None
            };
            run_cargo_check(
                &CheckSession {
                    rt: &rt,
                    common,
                    target_dir,
                    report_dir: &report_dir,
                },
                &CheckPass {
                    cache_dir: pass1_cache,
                    cha_index_path: None,
                    packages: &pkg_refs,
                    deep_mir: false,
                    quiet_compiler: pass1_quiet,
                },
            )?;
        }
        AnalysisMode::Deep => {
            let pkg_refs: Vec<&str> = selected.iter().map(|p| p.spec.as_str()).collect();
            run_cargo_check(
                &CheckSession {
                    rt: &rt,
                    common,
                    target_dir,
                    report_dir: &report_dir,
                },
                &CheckPass {
                    cache_dir: Some(&cache_dir),
                    cha_index_path: None,
                    packages: &pkg_refs,
                    deep_mir: true,
                    quiet_compiler: pass1_quiet,
                },
            )?;
        }
    }

    // Layer 3B: Opt-in workspace closed-world CHA (Pass 2, up to 2 fixed-point rounds)
    if common.closed_world {
        let mut caches = load_all_caches(&cache_dir);
        let mut cha_index =
            WorkspaceChaIndex::merge_from_caches(&caches, common.open_traits.clone());

        if !cha_index.trait_impls.is_empty() {
            // Identify all workspace packages whose Pass-1 unresolved `Virtual` calls match
            // at least one closed trait in `cha_index`.
            let affected_crates: FxHashSet<String> = caches
                .iter()
                .filter(|c| {
                    c.unresolved_virtual_methods
                        .iter()
                        .any(|m| cha_index.lookup(m, m).is_some())
                })
                .map(|c| c.crate_name.clone())
                .collect();

            let affected_pkgs: Vec<SelectedPkg> = selected
                .iter()
                .filter(|p| {
                    let norm = p.name.replace('-', "_");
                    affected_crates.contains(&norm) || affected_crates.contains(&p.name)
                })
                .cloned()
                .collect();

            if !affected_pkgs.is_empty() {
                let cha_path = target_dir.join("workspace_cha.json");
                let deep_mir = matches!(mode, AnalysisMode::Deep);
                // Pass all selected workspace packages so Cargo preserves identical workspace
                // feature unification; only `affected_pkgs` have their fingerprints invalidated
                // so unaffected crates remain cached!
                let all_pkg_refs: Vec<&str> = selected.iter().map(|p| p.spec.as_str()).collect();

                for _round in 0..2 {
                    cha_index.save_json(&cha_path)?;
                    let prev_fp = cha_index.effect_fingerprint();
                    invalidate_package_fingerprints(target_dir, &affected_pkgs);
                    run_cargo_check(
                        &CheckSession {
                            rt: &rt,
                            common,
                            target_dir,
                            report_dir: &report_dir,
                        },
                        &CheckPass {
                            cache_dir: Some(&cache_dir),
                            cha_index_path: Some(&cha_path),
                            packages: &all_pkg_refs,
                            deep_mir,
                            quiet_compiler,
                        },
                    )?;
                    caches = load_all_caches(&cache_dir);
                    cha_index =
                        WorkspaceChaIndex::merge_from_caches(&caches, common.open_traits.clone());
                    if cha_index.effect_fingerprint() == prev_fp {
                        break;
                    }
                }
            }
        }
    }

    // Collect all generated CrateReport JSONs from `report_dir`
    let mut crates = Vec::new();
    for entry in fs::read_dir(&report_dir)? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            let rep = CrateReport::load_json(&path)
                .with_context(|| format!("failed to load report `{}`", path.display()))?;
            crates.push(rep);
        }
    }
    crates.sort_by(|a, b| a.crate_name.cmp(&b.crate_name));

    Ok(WorkspaceReport::from_crates(crates))
}

/// The parts of the `cargo check` runs of one analysis that every pass shares.
#[derive(Clone, Copy)]
pub(crate) struct CheckSession<'a> {
    rt: &'a RuntimeEnv,
    common: &'a CommonArgs,
    target_dir: &'a Path,
    report_dir: &'a Path,
}

/// One `cargo check` run of the lint.
#[derive(Clone, Copy)]
pub(crate) struct CheckPass<'a> {
    /// The directory of the summary caches that the run reads and writes.
    cache_dir: Option<&'a Path>,
    /// The workspace index of trait implementations of `--closed-world`.
    cha_index_path: Option<&'a Path>,
    /// The packages to check; none for the selection of `common`.
    packages: &'a [&'a str],
    /// Build with `-Zalways-encode-mir`.
    deep_mir: bool,
    /// Keep the compiler's output to errors.
    quiet_compiler: bool,
}

/// Runs `cargo check` with the lint for one pass.
pub(crate) fn run_cargo_check(session: &CheckSession<'_>, pass: &CheckPass<'_>) -> Result<()> {
    let CheckSession {
        rt,
        common,
        target_dir,
        report_dir,
    } = *session;
    let CheckPass {
        cache_dir,
        cha_index_path,
        packages,
        deep_mir,
        quiet_compiler,
    } = *pass;
    // The toolchain's own cargo and rustc: a version-manager shim (mise, proxies with a pinned
    // `RUSTUP_TOOLCHAIN`) would otherwise compile with another toolchain the lint cannot load into.
    let mut cmd = Command::new(rt.toolchain_bin.join("cargo"));
    cmd.arg("check");
    if let Some(mp) = &common.manifest_path {
        cmd.arg("--manifest-path").arg(mp);
    }
    // Mode-isolated target directory so `--mode deep` (`-Zalways-encode-mir`) doesn't thrash
    // cached fingerprints from `--mode fast` or `--mode cached`.
    let mode_target_dir = target_dir.join(if deep_mir { "deep" } else { "std" });
    cmd.arg("--target-dir").arg(&mode_target_dir);
    if packages.is_empty() {
        if common.workspace {
            cmd.arg("--workspace");
        }
    } else {
        for p in packages {
            cmd.arg("-p").arg(p);
        }
    }
    if common.all_features {
        cmd.arg("--all-features");
    } else {
        if common.no_default_features {
            cmd.arg("--no-default-features");
        }
        if !common.features.is_empty() {
            cmd.arg("--features").arg(common.features.join(","));
        }
    }
    if common.lib {
        cmd.arg("--lib");
    }
    if common.bins {
        cmd.arg("--bins");
    }
    if common.tests {
        cmd.arg("--tests");
    }
    if common.examples {
        cmd.arg("--examples");
    }

    // Cap lints at `warn` so target workspaces with `[workspace.lints.rust] warnings = "deny"`
    // still finish compiling and emit complete HeapGuard diagnostics/reports; CI gating is handled
    // explicitly via `--deny-alloc` and `--assert-alloc-free`.
    let mut rustflags = env::var("RUSTFLAGS").unwrap_or_default();
    rustflags.push_str(" --cap-lints=warn");
    if deep_mir {
        rustflags.push_str(" -Zalways-encode-mir");
    }

    // The driver links to the toolchain's `rustc_driver` library: Windows finds it on `PATH` (the
    // toolchain's `bin`), Linux and macOS on the dynamic library path (the toolchain's `lib`).
    let prepend = |var: &str, dir: PathBuf| -> Result<std::ffi::OsString> {
        let cur = env::var_os(var).unwrap_or_default();
        Ok(env::join_paths(
            std::iter::once(dir).chain(env::split_paths(&cur)),
        )?)
    };
    cmd.env("PATH", prepend("PATH", rt.toolchain_bin.clone())?);
    let dylib_var = match env::consts::OS {
        "windows" => None,
        "macos" => Some("DYLD_LIBRARY_PATH"),
        _ => Some("LD_LIBRARY_PATH"),
    };
    if let (Some(var), Some(toolchain)) = (dylib_var, rt.toolchain_bin.parent()) {
        cmd.env(var, prepend(var, toolchain.join("lib"))?);
    }

    let dylint_libs = serde_json::to_string(&[rt.lint_lib_path.to_string_lossy().as_ref()])?;

    // An empty `RUSTC_WRAPPER` overrides a configured `build.rustc-wrapper`: a caching wrapper
    // (sccache) would replay cached outputs without running the lint and writing its reports.
    cmd.env("RUSTC", rt.toolchain_bin.join("rustc"))
        .env("RUSTC_WRAPPER", "")
        .env("RUSTUP_TOOLCHAIN", &rt.toolchain)
        .env("DYLINT_LIBS", dylint_libs)
        .env("RUSTC_WORKSPACE_WRAPPER", &rt.driver_path)
        .env("HEAPGUARD_REPORT_DIR", report_dir)
        .env(
            "HEAPGUARD_MAX_DEPTH",
            common.resolved_max_depth().to_string(),
        )
        .env(
            "HEAPGUARD_INCLUDE_UNWIND",
            if common.include_unwind { "1" } else { "0" },
        )
        .env(
            "HEAPGUARD_INCLUDE_DERIVES",
            if common.include_derives { "1" } else { "0" },
        )
        .env("HEAPGUARD_QUIET", if quiet_compiler { "1" } else { "0" });

    // Unset, the lint keeps its own default.
    match common.max_fn_targets {
        Some(max) => cmd.env("HEAPGUARD_MAX_FN_TARGETS", max.to_string()),
        None => cmd.env_remove("HEAPGUARD_MAX_FN_TARGETS"),
    };
    if !rustflags.trim().is_empty() {
        cmd.env("RUSTFLAGS", rustflags.trim());
    }
    if let Some(cdir) = cache_dir {
        cmd.env("HEAPGUARD_CACHE_DIR", cdir);
    }
    if let Some(cha_path) = cha_index_path {
        cmd.env("HEAPGUARD_CHA_INDEX", cha_path);
    } else {
        cmd.env_remove("HEAPGUARD_CHA_INDEX");
    }
    if !common.custom_allocators.is_empty() {
        cmd.env(
            "HEAPGUARD_CUSTOM_ALLOCATORS",
            common.custom_allocators.join(","),
        );
    }
    if !common.assume_alloc_free.is_empty() {
        cmd.env(
            "HEAPGUARD_ASSUME_ALLOC_FREE",
            // One rule per line: a rule of a generic instance holds commas.
            common.assume_alloc_free.join("\n"),
        );
    }

    if !quiet_compiler {
        let status = cmd.status().context("failed to execute `cargo check`")?;
        if !status.success() {
            bail!("`cargo check` failed with exit code {:?}", status.code());
        }
        return Ok(());
    }

    // Cargo replays the cached diagnostics of every fresh crate (those of an earlier run that was
    // not quiet included), whatever `HEAPGUARD_QUIET` says. As JSON messages on stdout they never
    // reach the terminal; only the errors of a failed build are printed.
    cmd.args(["--quiet", "--message-format=json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let output = cmd.output().context("failed to execute `cargo check`")?;
    if !output.status.success() {
        for line in output.stdout.split(|&b| b == b'\n') {
            let Ok(msg) = serde_json::from_slice::<serde_json::Value>(line) else {
                continue;
            };
            let message = &msg["message"];
            if msg["reason"] == "compiler-message"
                && message["level"]
                    .as_str()
                    .is_some_and(|l| l.starts_with("error"))
                && let Some(rendered) = message["rendered"].as_str()
            {
                eprint!("{rendered}");
            }
        }
        bail!(
            "`cargo check` failed with exit code {:?}",
            output.status.code()
        );
    }
    Ok(())
}

pub(crate) fn load_all_caches(cache_dir: &Path) -> Vec<CrateSummaryCache> {
    let mut caches = Vec::new();
    if let Ok(entries) = fs::read_dir(cache_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json")
                && let Ok(cache) = CrateSummaryCache::load_json(&path)
            {
                caches.push(cache);
            }
        }
    }
    caches
}
