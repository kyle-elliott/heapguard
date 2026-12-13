//! The analysis of a workspace: the `cargo check` runs of the lint in each mode, the summary
//! caches between them, and the reports that they write.

use crate::AnalysisMode;
use crate::args::CommonArgs;
use crate::packages::{
    DEEP_TARGET_SUBDIR, STD_TARGET_SUBDIR, SelectedPkg, invalidate_package_fingerprints,
    select_packages, topological_order, workspace_members,
};
use crate::runtime::{RuntimeEnv, discover_runtime};
use anyhow::{Context, Result, bail};
use cargo_metadata::MetadataCommand;
use heapguard_report::{
    CONFIG_PATH_ENV, CrateReport, CrateSummaryCache, DiagnosticFilter, LEGACY_ENV_VARS,
    LintRunConfig, WorkspaceChaIndex, WorkspaceReport,
};
use rustc_hash::FxHashSet;
use std::env;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub(crate) fn execute_analysis(
    common: &CommonArgs,
    filter: DiagnosticFilter,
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
    invalidate_package_fingerprints(
        target_dir,
        common.profile_dir(),
        &workspace_members(&metadata),
    );

    let session = CheckSession {
        rt: &rt,
        common,
        filter,
        target_dir,
        report_dir: &report_dir,
    };

    let pass1_quiet = quiet_compiler || common.closed_world;
    match mode {
        AnalysisMode::Cached => {
            let ordered = topological_order(&metadata, &selected);
            for pkg in &ordered {
                run_cargo_check(
                    &session,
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
                &session,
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
                &session,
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
        let mut caches = CrateSummaryCache::load_dir(&cache_dir);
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
                .filter(|p| affected_crates.iter().any(|c| p.matches_crate_name(c)))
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
                    invalidate_package_fingerprints(
                        target_dir,
                        common.profile_dir(),
                        &affected_pkgs,
                    );
                    run_cargo_check(
                        &session,
                        &CheckPass {
                            cache_dir: Some(&cache_dir),
                            cha_index_path: Some(&cha_path),
                            packages: &all_pkg_refs,
                            deep_mir,
                            quiet_compiler,
                        },
                    )?;
                    caches = CrateSummaryCache::load_dir(&cache_dir);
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
    let crates = CrateReport::load_dir(&report_dir)
        .with_context(|| format!("failed to load reports from `{}`", report_dir.display()))?;
    check_every_package_reported(common, &selected, &crates, target_dir)?;

    let mut report = WorkspaceReport::from_crates(crates);
    report.apply_filter(filter);
    Ok(report)
}

/// Fails when a selected package wrote no report: cargo did not run the lint on it (a fresh
/// fingerprint that the invalidation missed), and a gate must not pass on missing data. Only a
/// selection that checks the library and binary targets is checked; `--tests` and `--examples`
/// alone name other crates.
fn check_every_package_reported(
    common: &CommonArgs,
    selected: &[SelectedPkg],
    crates: &[CrateReport],
    target_dir: &Path,
) -> Result<()> {
    let checks_lib_and_bins = common.lib || common.bins || !(common.tests || common.examples);
    if !checks_lib_and_bins {
        return Ok(());
    }
    let missing: Vec<&str> = selected
        .iter()
        .filter(|pkg| {
            !pkg.crate_names.is_empty()
                && !crates
                    .iter()
                    .any(|c| pkg.crate_names.contains(&c.crate_name))
        })
        .map(|pkg| pkg.name.as_str())
        .collect();
    if !missing.is_empty() {
        bail!(
            "the lint wrote no report for {}: cargo did not run it on these packages; remove `{}` \
             and run again",
            missing.join(", "),
            target_dir.display()
        );
    }
    Ok(())
}

/// The parts of the `cargo check` runs of one analysis that every pass shares.
#[derive(Clone, Copy)]
pub(crate) struct CheckSession<'a> {
    rt: &'a RuntimeEnv,
    common: &'a CommonArgs,
    filter: DiagnosticFilter,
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
        filter,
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
    let mode_target_dir = target_dir.join(if deep_mir {
        DEEP_TARGET_SUBDIR
    } else {
        STD_TARGET_SUBDIR
    });
    cmd.arg("--target-dir").arg(&mode_target_dir);
    // A configured `build.build-dir` (for example `{workspace-root}/target/build` in the user's
    // cargo configuration) would move the fingerprints out of the mode directory: the
    // invalidation of `invalidate_package_fingerprints` would miss them, and cargo would not run
    // the lint again on a crate that it holds fresh. The command line takes precedence over the
    // configuration files and the environment.
    let build_dir = toml::Value::String(mode_target_dir.to_string_lossy().into_owned());
    cmd.arg("--config")
        .arg(format!("build.build-dir={build_dir}"));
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
    if let Some(profile) = &common.profile {
        cmd.arg("--profile").arg(profile);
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

    let run_config = LintRunConfig {
        max_call_depth: common.resolved_max_depth(),
        max_fn_targets: common.resolved_max_fn_targets(),
        include_unwind_paths: common.include_unwind,
        include_drops: true,
        skip_derive_macros: !common.include_derives,
        ignore_cold: filter.ignore_cold,
        no_unknown: filter.no_unknown,
        quiet: quiet_compiler,
        custom_allocators: common.custom_allocators.clone(),
        assume_alloc_free: common.assume_alloc_free.clone(),
        report_path: None,
        report_dir: Some(report_dir.to_path_buf()),
        cache_out_path: None,
        cache_dir: cache_dir.map(Path::to_path_buf),
        summary_cache_paths: Vec::new(),
        cha_index_path: cha_index_path.map(Path::to_path_buf),
    };
    let run_config_path = target_dir.join("run_config.json");
    run_config.save_json(&run_config_path)?;

    // An empty `RUSTC_WRAPPER` overrides a configured `build.rustc-wrapper`: a caching wrapper
    // (sccache) would replay cached outputs without running the lint and writing its reports.
    cmd.env("RUSTC", rt.toolchain_bin.join("rustc"))
        .env("RUSTC_WRAPPER", "")
        .env("RUSTUP_TOOLCHAIN", &rt.toolchain)
        .env("DYLINT_LIBS", dylint_libs)
        .env("RUSTC_WORKSPACE_WRAPPER", &rt.driver_path)
        .env(CONFIG_PATH_ENV, &run_config_path);
    for var in LEGACY_ENV_VARS {
        cmd.env_remove(var);
    }
    if !rustflags.trim().is_empty() {
        cmd.env("RUSTFLAGS", rustflags.trim());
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
