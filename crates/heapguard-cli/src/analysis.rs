//! The analysis of a workspace: the `cargo check` runs of the lint in each mode, the summary
//! caches between them, and the reports that they write.

use crate::AnalysisMode;
use crate::args::CommonArgs;
use crate::cargo_output::{
    ToolchainFailures, forward_and_scan, keep_terminal_output, print_errors,
};
use crate::packages::{
    SelectedPkg, example_and_bench_kinds, invalidate_package_fingerprints, select_packages,
    workspace_members,
};
use crate::runtime::{LintedCrates, RuntimeEnv, discover_runtime, target_spec_name};
use anyhow::{Context, Result, bail};
use cargo_metadata::{Metadata, MetadataCommand};
use heapguard_report::{
    CONFIG_PATH_ENV, CrateReport, CrateSummaryCache, DiagnosticFilter, LintRunConfig, RuleFlag,
    SUMMARY_OPTIONS_ENV, TargetKind, WorkspaceChaIndex, WorkspaceReport, open_trait_matches,
};
use rustc_hash::{FxHashMap, FxHashSet};
use std::env;
use std::fs;
use std::io::{self, BufReader};
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::thread;

/// The rounds of closed-world Pass 2 at most, each a `cargo check` of the affected packages with
/// the index of trait implementations of the round before; the rounds stop early when the effects
/// of the index stop changing. The first round resolves the `dyn` calls with the impl summaries of
/// Pass 1, and the second carries the effects that the first resolved inside the impls themselves
/// (an impl that calls through another workspace trait). A deeper chain keeps the effects of the
/// second round: each further round costs another `cargo check`.
const MAX_CHA_ROUNDS: usize = 2;

/// The flag that caps lints at `warn`, so that workspaces with `[workspace.lints.rust] warnings =
/// "deny"` still finish compiling and emit complete HeapGuard diagnostics and reports; the gates
/// are `--deny-alloc` and `--assert-alloc-free`.
const CAP_LINTS_WARN: &str = "--cap-lints=warn";

/// The flag that turns off the MIR inliner, which the Dylint driver never runs (it analyzes the
/// crates that it compiles at `-Zmir-opt-level=0`, as Clippy does): the dependencies whose MIR
/// the walk reads build with it, so their MIR keeps the calls that the models describe. Their
/// other MIR optimizations stay, which leave the MIR of an unoptimized profile as it was.
const NO_MIR_INLINING: &str = "-Zinline-mir=no";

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
    // The files of a run for `--target` stay apart from those of the host and the other targets,
    // in a directory named as Cargo names the directory of the target's build.
    let target_run_dir;
    let run_dir: &Path = match common.target.as_deref() {
        Some(target) => {
            target_run_dir = target_dir.join(target_spec_name(target).unwrap_or(target));
            target_run_dir.as_path()
        }
        None => target_dir,
    };
    let report_dir = run_dir.join("reports");
    let cache_dir = run_dir.join("cache");
    let uses_caches = mode.uses_summary_caches(common.closed_world);

    // Clear stale reports from previous runs so the returned WorkspaceReport only includes this run
    if report_dir.exists() {
        let _ = fs::remove_dir_all(&report_dir);
    }
    fs::create_dir_all(&report_dir)?;
    if uses_caches && cache_dir.exists() {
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

    let target_kinds = example_and_bench_kinds(&metadata);
    let session = CheckSession {
        rt: &rt,
        metadata: &metadata,
        common,
        filter,
        mode,
        cache_dir: uses_caches.then_some(cache_dir.as_path()),
        target_dir,
        run_dir,
        report_dir: &report_dir,
        target_kinds: &target_kinds,
    };
    // Every selected package in one `cargo check`, so that Cargo unifies the features of the
    // workspace as a plain check of the selection does. The summary caches of `cached` and `deep`
    // need no order of their own: cargo starts a crate only once the metadata of the workspace
    // crates that it depends on exists, and rustc writes that metadata after the analysis, in
    // which the lint wrote their summary caches.
    let selected_specs: Vec<&str> = selected.iter().map(|p| p.spec.as_str()).collect();

    // The terminal shows the diagnostics of the last check of each crate, once. A single
    // `cargo check` prints them itself. The checks of `--closed-world` keep theirs from the
    // terminal, and one more check, which finds every crate fresh, has cargo replay the
    // diagnostics of the last check of each.
    let output = if quiet_compiler {
        CompilerOutput::Quiet
    } else if common.closed_world {
        CompilerOutput::Captured
    } else {
        CompilerOutput::Shown
    };
    run_cargo_check(
        &session,
        &CheckPass {
            cha_index_path: None,
            packages: &selected_specs,
            output,
        },
    )?;

    let cha_index_path = if common.closed_world {
        run_closed_world_rounds(&session, &cache_dir, &selected, &selected_specs, output)?
    } else {
        None
    };
    if output == CompilerOutput::Captured {
        // With the index of the rounds, so that a crate that cargo would check again is analyzed
        // as the rounds left it.
        run_cargo_check(
            &session,
            &CheckPass {
                cha_index_path: cha_index_path.as_deref(),
                packages: &selected_specs,
                output: CompilerOutput::Shown,
            },
        )?;
    }

    // Collect all generated CrateReport JSONs from `report_dir`. The lint left out the diagnostics
    // that `filter` excludes before it wrote them (`run_config.json`).
    let crates = CrateReport::load_dir(&report_dir)
        .with_context(|| format!("failed to load reports from `{}`", report_dir.display()))?;
    check_every_package_reported(common, &selected, &crates, target_dir)?;
    warn_of_unmatched_rules(common, &crates, &cache_dir);
    let report = WorkspaceReport::from_crates(crates);
    warn_of_dependency_contract_violations(&report);
    Ok(report)
}

/// Warns of the impls of dependencies that break a contract of the run, a line each (the report
/// holds their witnesses): the gates do not fail on them, as the program may install another
/// impl, but a `dyn` call that reaches one breaks the assumption of the contract.
fn warn_of_dependency_contract_violations(report: &WorkspaceReport) {
    for (violation, _) in report
        .contract_violations()
        .into_iter()
        .filter(|(_, in_workspace)| !in_workspace)
    {
        eprintln!(
            "heapguard: warning: in the dependency `{}`, {}",
            violation.crate_name,
            violation.headline()
        );
    }
}

/// Warns of each rule of `--assume-alloc-free`, `--custom-allocator` and `--contract` that
/// matched no function, `dyn` call or impl in any crate of the run (`CrateReport::rule_matches`),
/// and under `--closed-world` of each pattern of `--open-trait` that names no trait method of an
/// unresolved call in the summary caches of the run. A warning, not a failure: a rule may name a
/// function that the selected targets do not build.
fn warn_of_unmatched_rules(common: &CommonArgs, crates: &[CrateReport], cache_dir: &Path) {
    let mut matches: FxHashMap<(RuleFlag, &str), u64> = FxHashMap::default();
    for rule in crates.iter().flat_map(|krate| &krate.rule_matches) {
        *matches.entry((rule.flag, rule.rule.as_str())).or_default() += u64::from(rule.matches);
    }
    let rules = [
        (RuleFlag::AssumeAllocFree, &common.assume_alloc_free),
        (RuleFlag::Allocator, &common.custom_allocators),
    ];
    for (flag, list) in rules {
        for rule in list
            .iter()
            .map(|rule| rule.trim())
            .filter(|rule| !rule.is_empty())
        {
            if matches.get(&(flag, rule)).copied().unwrap_or(0) == 0 {
                eprintln!(
                    "heapguard: warning: {} `{rule}` matched no function in any analyzed crate",
                    flag.option()
                );
            }
        }
    }
    for contract in &common.contracts {
        let method = contract.method.as_str();
        if matches
            .get(&(RuleFlag::Contract, method))
            .copied()
            .unwrap_or(0)
            == 0
        {
            eprintln!(
                "heapguard: warning: {} `{method}` matched no `dyn` call or impl of a trait \
                 method in any analyzed crate",
                RuleFlag::Contract.option()
            );
        }
    }
    if common.closed_world && !common.open_traits.is_empty() {
        let caches = CrateSummaryCache::load_dir(cache_dir);
        for pattern in common
            .open_traits
            .iter()
            .map(|pattern| pattern.trim())
            .filter(|pattern| !pattern.is_empty())
        {
            let opens = caches
                .iter()
                .flat_map(|cache| &cache.unresolved_virtual_methods)
                .any(|method| open_trait_matches(pattern, &method.path));
            if !opens {
                eprintln!(
                    "heapguard: warning: {} `{pattern}` matched no trait method of an unresolved \
                     call in any analyzed crate",
                    RuleFlag::OpenTrait.option()
                );
            }
        }
    }
}

/// Closed-world Pass 2: checks the packages again whose Pass-1 unresolved `dyn` calls the
/// workspace index of trait implementations closes, with that index, for up to
/// [`MAX_CHA_ROUNDS`] rounds. Every selected package takes part in each check, for the feature
/// unification of Pass 1; only the affected ones lose their fingerprints, the others stay fresh.
/// Returns the file of the index that the last round read, when a round ran.
fn run_closed_world_rounds(
    session: &CheckSession<'_>,
    cache_dir: &Path,
    selected: &[SelectedPkg],
    selected_specs: &[&str],
    output: CompilerOutput,
) -> Result<Option<PathBuf>> {
    let CheckSession {
        common,
        target_dir,
        run_dir,
        ..
    } = *session;
    let (caches, mut cha_index) = load_cha_index(cache_dir, &common.open_traits);
    if cha_index.trait_impls.is_empty() {
        return Ok(None);
    }
    let affected_packages: FxHashSet<&str> = caches
        .iter()
        .filter(|c| {
            c.unresolved_virtual_methods
                .iter()
                .any(|m| cha_index.closes(m.method, &m.path).is_some())
        })
        .map(|c| c.package.as_str())
        .collect();
    let affected_pkgs: Vec<SelectedPkg> = selected
        .iter()
        .filter(|p| affected_packages.contains(p.name.as_str()))
        .cloned()
        .collect();
    if affected_pkgs.is_empty() {
        return Ok(None);
    }

    let cha_path = run_dir.join("workspace_cha.json");
    for _ in 0..MAX_CHA_ROUNDS {
        cha_index.save_json(&cha_path)?;
        let prev_fp = cha_index.effect_fingerprint();
        invalidate_package_fingerprints(target_dir, common.profile_dir(), &affected_pkgs);
        run_cargo_check(
            session,
            &CheckPass {
                cha_index_path: Some(&cha_path),
                packages: selected_specs,
                output,
            },
        )?;
        cha_index = load_cha_index(cache_dir, &common.open_traits).1;
        if cha_index.effect_fingerprint() == prev_fp {
            break;
        }
    }
    Ok(Some(cha_path))
}

/// The summary caches of `cache_dir`, and the workspace index of trait implementations that they
/// export, with the traits of `--open-trait` kept open.
fn load_cha_index(
    cache_dir: &Path,
    open_traits: &[String],
) -> (Vec<CrateSummaryCache>, WorkspaceChaIndex) {
    let caches = CrateSummaryCache::load_dir(cache_dir);
    let index = WorkspaceChaIndex::merge_from_caches(&caches, open_traits);
    (caches, index)
}

/// Fails when a selected package wrote no report of its own (that of a crate of the same name in
/// another member does not count): cargo did not run the lint on it (a fresh fingerprint that the
/// invalidation missed), and a gate must not pass on missing data. Only a selection that checks
/// the library and binary targets is checked; `--tests` and `--examples` alone name other crates.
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
    let missing = unreported_packages(selected, crates);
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

/// The packages of `selected` with a library or a binary of which `crates` holds no report.
fn unreported_packages<'a>(selected: &'a [SelectedPkg], crates: &[CrateReport]) -> Vec<&'a str> {
    selected
        .iter()
        .filter(|pkg| pkg.has_lib_or_bin && !crates.iter().any(|c| c.package == pkg.name))
        .map(|pkg| pkg.name.as_str())
        .collect()
}

/// The parts of the `cargo check` runs of one analysis that every pass shares.
#[derive(Clone, Copy)]
pub(crate) struct CheckSession<'a> {
    rt: &'a RuntimeEnv,
    /// The packages of the workspace and of its dependencies, which explain a failed check.
    metadata: &'a Metadata,
    common: &'a CommonArgs,
    filter: DiagnosticFilter,
    /// The analysis mode, which sets the target subdirectory and `-Zalways-encode-mir`.
    mode: AnalysisMode,
    /// The directory of the summary caches that the runs read and write, when the mode uses them.
    cache_dir: Option<&'a Path>,
    /// HeapGuard's target directory, with the build directory of each mode.
    target_dir: &'a Path,
    /// The directory of the files of the run (`run_config.json`, the index of `--closed-world`):
    /// `target_dir`, or its subdirectory of the `--target`.
    run_dir: &'a Path,
    report_dir: &'a Path,
    /// The kind of each example and bench of the workspace members, by its root file.
    target_kinds: &'a FxHashMap<PathBuf, TargetKind>,
}

/// What a `cargo check` run of the lint prints. Each prints the errors of a failed build, and
/// what the pinned toolchain explains of them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompilerOutput {
    /// The errors of a failed build only; the lint emits no diagnostics.
    Quiet,
    /// Cargo's progress and the errors of a failed build. The lint emits its diagnostics, and
    /// cargo replays them in a later run that finds the crate fresh.
    Captured,
    /// All of it: the diagnostics of the lint, those that cargo replays for fresh crates, and
    /// cargo's progress.
    Shown,
}

/// One `cargo check` run of the lint.
#[derive(Clone, Copy)]
pub(crate) struct CheckPass<'a> {
    /// The workspace index of trait implementations of `--closed-world`.
    cha_index_path: Option<&'a Path>,
    /// The packages to check; none for the selection of `common`.
    packages: &'a [&'a str],
    /// What the run prints.
    output: CompilerOutput,
}

/// Runs `cargo check` with the lint for one pass.
pub(crate) fn run_cargo_check(session: &CheckSession<'_>, pass: &CheckPass<'_>) -> Result<()> {
    let CheckSession {
        rt,
        metadata,
        common,
        filter,
        mode,
        cache_dir,
        target_dir,
        run_dir,
        report_dir,
        target_kinds,
    } = *session;
    let CheckPass {
        cha_index_path,
        packages,
        output,
    } = *pass;
    let linted = if mode.summarizes_dependencies() {
        LintedCrates::All
    } else {
        LintedCrates::Members
    };
    let mut cmd = rt.cargo_with_lint(linted)?;
    cmd.arg("check");
    if let Some(mp) = &common.manifest_path {
        cmd.arg("--manifest-path").arg(mp);
    }
    let mode_target_dir = target_dir.join(mode.target_subdir());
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
    if let Some(target) = &common.target {
        cmd.arg("--target").arg(target);
    }

    let mut rustflags = env::var("RUSTFLAGS").unwrap_or_default();
    rustflags.push(' ');
    rustflags.push_str(CAP_LINTS_WARN);
    if mode.encodes_all_mir() {
        rustflags.push_str(" -Zalways-encode-mir");
    }
    if mode.reads_dependency_mir() {
        rustflags.push(' ');
        rustflags.push_str(NO_MIR_INLINING);
    }
    // Cargo applies `RUSTFLAGS` only to the crates of the target when it builds for another one
    // (`--target`, a `build.target`): the driver adds the cap to each workspace crate that it
    // checks, so to the procedural macros that Cargo builds for the host too.
    let mut driver_rustflags = env::var("DYLINT_RUSTFLAGS").unwrap_or_default();
    driver_rustflags.push(' ');
    driver_rustflags.push_str(CAP_LINTS_WARN);

    let run_config = LintRunConfig {
        max_recursion: common.resolved_max_recursion(),
        max_fn_targets: common.resolved_max_fn_targets(),
        max_conditions: common.resolved_max_conditions(),
        max_specializations: common.resolved_max_specializations(),
        include_unwind_paths: common.include_unwind,
        skip_derive_macros: !common.include_derives,
        ignore_cold: filter.ignore_cold,
        no_unknown: filter.no_unknown,
        deny_foreign_alloc: filter.deny_foreign_alloc,
        quiet: output == CompilerOutput::Quiet,
        custom_allocators: common.custom_allocators.clone(),
        assume_alloc_free: common.assume_alloc_free.clone(),
        contracts: common.contracts.clone(),
        report_dir: Some(report_dir.to_path_buf()),
        cache_dir: cache_dir.map(Path::to_path_buf),
        cha_index_path: cha_index_path.map(Path::to_path_buf),
        target_kinds: target_kinds.clone(),
        workspace_members: if linted == LintedCrates::All {
            metadata
                .workspace_packages()
                .into_iter()
                .filter_map(|pkg| pkg.manifest_path.parent())
                .map(|dir| dir.as_std_path().to_path_buf())
                .collect()
        } else {
            Vec::new()
        },
        ..LintRunConfig::default()
    };
    let run_config_path = run_dir.join("run_config.json");
    run_config.save_json(&run_config_path)?;
    if linted == LintedCrates::All {
        cmd.env(SUMMARY_OPTIONS_ENV, run_config.summary_options());
    }

    cmd.env("DYLINT_RUSTFLAGS", driver_rustflags.trim_start())
        .env(CONFIG_PATH_ENV, &run_config_path);
    if !rustflags.trim().is_empty() {
        cmd.env("RUSTFLAGS", rustflags.trim());
    }

    // Cargo's error output goes through this process, which scans it for the failures that the
    // pinned toolchain explains, with the colors and the progress bar of a terminal; a quiet run
    // has no progress bar.
    keep_terminal_output(&mut cmd, output != CompilerOutput::Quiet);
    cmd.stderr(Stdio::piped());
    // Cargo replays the cached diagnostics of every fresh crate (those of an earlier run that was
    // not quiet included), whatever `HEAPGUARD_QUIET` says. As JSON messages on stdout they never
    // reach the terminal; only the errors of a failed build are printed, and cargo's progress
    // unless the run is quiet.
    if output != CompilerOutput::Shown {
        if output == CompilerOutput::Quiet {
            cmd.arg("--quiet");
        }
        cmd.arg("--message-format=json").stdout(Stdio::piped());
    }
    let mut child = cmd.spawn().context("failed to execute `cargo check`")?;
    let stderr = child
        .stderr
        .take()
        .context("no error output of `cargo check`")?;
    let stdout = child.stdout.take();
    let (status, failures) = thread::scope(|scope| -> Result<_> {
        let forwarded = scope.spawn(move || forward_and_scan(BufReader::new(stderr), io::stderr()));
        let mut failures = ToolchainFailures::default();
        if let Some(stdout) = stdout {
            print_errors(BufReader::new(stdout), &mut failures)
                .context("failed to read the output of `cargo check`")?;
        }
        let status = child.wait().context("failed to wait for `cargo check`")?;
        let scanned = forwarded
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            .context("failed to read the error output of `cargo check`")?;
        failures.merge(scanned);
        Ok((status, failures))
    })?;
    if !status.success() {
        let mut message = format!("`cargo check` failed with exit code {:?}", status.code());
        for explanation in failures.explain(metadata, &rt.toolchain) {
            message.push_str("\n  ");
            message.push_str(&explanation);
        }
        bail!(message);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use heapguard_report::SCHEMA_VERSION;

    /// kyle-elliott/heapguard#72: the report of `shared` of `a1` does not stand for the library
    /// `shared` of `a2`, whose report is missing.
    #[test]
    fn a_report_counts_only_for_its_own_package() {
        let selected = ["a1", "a2"].map(|name| SelectedPkg {
            name: name.to_owned(),
            spec: format!("{name}@0.1.0"),
            has_lib_or_bin: true,
        });
        let report = |package: &str| CrateReport {
            schema_version: SCHEMA_VERSION,
            crate_name: "shared".to_owned(),
            package: package.to_owned(),
            target_kind: TargetKind::Lib,
            is_bin: false,
            rule_matches: Vec::new(),
            contract_violations: Vec::new(),
            functions: Vec::new(),
            instances: Vec::new(),
            diagnostics: Vec::new(),
        };
        for (name, reported, missing) in [
            ("one member reported", &["a1"][..], &["a2"][..]),
            ("both members reported", &["a1", "a2"], &[]),
        ] {
            let crates: Vec<CrateReport> = reported.iter().map(|p| report(p)).collect();
            assert_eq!(unreported_packages(&selected, &crates), missing, "{name}");
        }
    }
}
