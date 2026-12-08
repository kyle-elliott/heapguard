mod config;

use anyhow::{Context, Result, anyhow, bail};
use cargo_metadata::{MetadataCommand, PackageId};
use clap::{Args, Parser, Subcommand, ValueEnum};
use config::HeapGuardFileConfig;
use heapguard_report::{
    CrateReport, CrateSummaryCache, FunctionMatch, FunctionReportEntry, LintCategory,
    WorkspaceChaIndex, WorkspaceReport, diff_reports, render_diff, render_effect_card,
    render_hotspots, render_workspace_summary, to_sarif,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

/// HeapGuard: interprocedural heap-allocation effect analyzer for Rust.
#[derive(Parser, Debug)]
#[command(name = "cargo-heapguard", bin_name = "cargo heapguard", version, about)]
struct Cli {
    #[command(subcommand)]
    command: SubCmd,
}

#[derive(Subcommand, Debug)]
enum SubCmd {
    /// Analyze a crate or workspace for heap allocation effects.
    Check(CheckArgs),
    /// Inspect the full inferred effect summary (heap, atomics, locks, blocking, panic, I/O, FFI)
    /// for one or more functions matching a query.
    Inspect(InspectArgs),
    /// Print a concise per-crate summary table of allocation-free vs allocating functions.
    Summary(SummaryArgs),
    /// List the top allocating functions across a crate or workspace.
    Hotspots(HotspotsArgs),
    /// Compare two structured JSON reports (`before.json` vs `after.json`) for regressions and improvements.
    Diff(DiffArgs),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum AnalysisMode {
    /// Local MIR + available upstream MIR + stdlib semantic models.
    Fast,
    /// Cross-crate summary caching in dependency order across the workspace.
    Cached,
    /// Rebuild with `-Zalways-encode-mir` for deep interprocedural coverage across dependencies.
    Deep,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum OutputFormat {
    /// Standard rustc/Dylint terminal diagnostics with allocation witnesses.
    Terminal,
    /// Terminal diagnostics followed by a per-crate summary table.
    Summary,
    /// Structured JSON (`WorkspaceReport`).
    Json,
    /// SARIF 2.1.0 JSON for CI / static analysis pipelines.
    Sarif,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum DiffFormat {
    /// Human-readable terminal diff table with regressions and improvements.
    Terminal,
    /// Structured JSON (`ReportDiff`).
    Json,
}

#[derive(Args, Debug, Clone)]
struct CommonArgs {
    /// Analysis mode (`fast`, `cached`, or `deep`). Defaults to `cached` (or `heapguard.toml`).
    #[arg(long, value_enum)]
    mode: Option<AnalysisMode>,

    /// Path to target `Cargo.toml`.
    #[arg(long)]
    manifest_path: Option<PathBuf>,

    /// Explicit path to a `heapguard.toml` configuration file (auto-discovered if omitted).
    #[arg(long)]
    config: Option<PathBuf>,

    /// Analyze only specific package(s) in the workspace.
    #[arg(short = 'p', long = "package")]
    packages: Vec<String>,

    /// Analyze all packages in the workspace.
    #[arg(long)]
    workspace: bool,

    /// Space or comma separated list of Cargo features to activate.
    #[arg(short = 'F', long = "features")]
    features: Vec<String>,

    /// Activate all available Cargo features.
    #[arg(long)]
    all_features: bool,

    /// Do not activate the `default` Cargo feature.
    #[arg(long)]
    no_default_features: bool,

    /// Check only the package's library target.
    #[arg(long)]
    lib: bool,

    /// Check all binary targets.
    #[arg(long)]
    bins: bool,

    /// Check all test targets.
    #[arg(long)]
    tests: bool,

    /// Check all example targets.
    #[arg(long)]
    examples: bool,

    /// Include compiler-generated `#[derive(...)]` macro implementations in diagnostics.
    #[arg(long)]
    include_derives: bool,

    /// Include panic/unwind cleanup paths.
    #[arg(long)]
    include_unwind: bool,

    /// Maximum interprocedural call depth (defaults to 32 or `heapguard.toml`).
    #[arg(long)]
    max_depth: Option<usize>,

    /// Additional custom allocator function path(s) to treat as Layer 1 terminals.
    #[arg(long = "custom-allocator")]
    custom_allocators: Vec<String>,

    /// External or FFI function path(s)/symbol(s) explicitly trusted as allocation-free.
    #[arg(long = "assume-alloc-free")]
    assume_alloc_free: Vec<String>,

    /// Enable opt-in workspace closed-world Class Hierarchy Analysis (CHA) to resolve
    /// cross-crate `dyn Trait` calls across all concrete implementations in the workspace.
    #[arg(long)]
    closed_world: bool,

    /// Trait path prefix(es) to keep open (unresolved) even under `--closed-world`
    /// (e.g., dynamic plugin / SDK boundary traits).
    #[arg(long = "open-trait")]
    open_traits: Vec<String>,

    /// Explicit path to the `heapguard_lint` dynamic library.
    #[arg(long)]
    lint_lib: Option<PathBuf>,

    /// Explicit path to `dylint-driver`.
    #[arg(long)]
    driver: Option<PathBuf>,

    /// Target directory used for isolated HeapGuard analysis builds.
    #[arg(long)]
    target_dir: Option<PathBuf>,
}

impl CommonArgs {
    fn resolved_mode(&self) -> AnalysisMode {
        self.mode.unwrap_or(AnalysisMode::Cached)
    }

    fn resolved_max_depth(&self) -> usize {
        self.max_depth.unwrap_or(32)
    }

    fn merge_file_config(&mut self, cfg: &HeapGuardFileConfig) -> Result<()> {
        if self.mode.is_none() {
            if let Some(mode_str) = &cfg.mode {
                self.mode = Some(match mode_str.trim().to_ascii_lowercase().as_str() {
                    "fast" => AnalysisMode::Fast,
                    "cached" => AnalysisMode::Cached,
                    "deep" => AnalysisMode::Deep,
                    other => bail!("invalid `mode` in heapguard.toml: `{other}` (expected fast, cached, or deep)"),
                });
            }
        }
        if self.max_depth.is_none() {
            self.max_depth = cfg.max_depth;
        }
        self.closed_world |= cfg.closed_world;
        self.include_derives |= cfg.include_derives;
        self.include_unwind |= cfg.include_unwind;
        self.all_features |= cfg.all_features;
        self.no_default_features |= cfg.no_default_features;
        for f in &cfg.features {
            if !self.features.contains(f) {
                self.features.push(f.clone());
            }
        }
        for alloc in &cfg.custom_allocators {
            if !self.custom_allocators.contains(alloc) {
                self.custom_allocators.push(alloc.clone());
            }
        }
        for pure_fn in &cfg.assume_alloc_free {
            if !self.assume_alloc_free.contains(pure_fn) {
                self.assume_alloc_free.push(pure_fn.clone());
            }
        }
        for tr in &cfg.open_traits {
            if !self.open_traits.contains(tr) {
                self.open_traits.push(tr.clone());
            }
        }
        Ok(())
    }
}

#[derive(Args, Debug)]
struct CheckArgs {
    #[command(flatten)]
    common: CommonArgs,

    /// Output format (`terminal`, `summary`, `json`, or `sarif`).
    #[arg(long, value_enum, default_value_t = OutputFormat::Terminal)]
    format: OutputFormat,

    /// Write structured JSON or SARIF output to this file instead of stdout.
    #[arg(short = 'o', long)]
    output: Option<PathBuf>,

    /// Fail with a non-zero exit code if the named function allocates or has unknown effects. The
    /// name is the whole path of the function as the report shows it (`parser::Frame::decode`,
    /// `<Heap as Source>::size`), optionally after its crate name, with or without its generic
    /// arguments.
    #[arg(long = "assert-alloc-free", value_name = "PATH")]
    assert_alloc_free: Vec<String>,

    /// Like `--assert-alloc-free`, for every function whose path is PREFIX or starts with
    /// `PREFIX::` (all the functions of a module or a type).
    #[arg(long = "assert-alloc-free-prefix", value_name = "PREFIX")]
    assert_alloc_free_prefix: Vec<String>,

    /// Fail with a non-zero exit code if any allocation diagnostic is emitted.
    #[arg(long)]
    deny_alloc: bool,

    /// Exclude `heap_unknown_effect` diagnostics from reports and `--deny-alloc` gates.
    #[arg(long)]
    no_unknown: bool,

    /// Leave out cold effects: those that run only on the way to a panic or an `Err` return
    /// (`return Err(..)`, `?`, `map_err`/`ok_or_else` closures), or in a `#[cold]` function of a
    /// non-standard crate. They drop out of the report, `--deny-alloc` and the allocation-free
    /// assertions.
    #[arg(long)]
    ignore_cold: bool,
}

#[derive(Args, Debug)]
struct InspectArgs {
    /// Function name or path substring to inspect (e.g., `decode_instruction`).
    query: String,

    #[command(flatten)]
    common: CommonArgs,

    /// Emit raw JSON for matching function entries instead of formatted effect cards.
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
struct SummaryArgs {
    #[command(flatten)]
    common: CommonArgs,
}

#[derive(Args, Debug)]
struct HotspotsArgs {
    /// Maximum number of functions to display.
    #[arg(long, default_value_t = 20)]
    top: usize,

    #[command(flatten)]
    common: CommonArgs,
}

#[derive(Args, Debug)]
struct DiffArgs {
    /// Baseline JSON report (`cargo heapguard check --format json -o before.json`).
    before: PathBuf,

    /// Candidate JSON report (`cargo heapguard check --format json -o after.json`).
    after: PathBuf,

    /// Output format (`terminal` or `json`).
    #[arg(long, value_enum, default_value_t = DiffFormat::Terminal)]
    format: DiffFormat,

    /// Write diff output to a file instead of stdout.
    #[arg(short = 'o', long)]
    output: Option<PathBuf>,

    /// Exit with a non-zero exit code if any function regressed (became allocating/unknown or gained allocation sites).
    #[arg(long)]
    fail_on_regression: bool,
}

struct RuntimeEnv {
    toolchain: String,
    toolchain_bin: PathBuf,
    driver_path: PathBuf,
    lint_lib_path: PathBuf,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("heapguard error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let mut raw_args: Vec<std::ffi::OsString> = env::args_os().collect();
    // When invoked via Cargo (`cargo heapguard ...`), Cargo passes `"heapguard"` as argv[1].
    if raw_args.get(1).is_some_and(|a| a == "heapguard") {
        raw_args.remove(1);
    }
    let cli = Cli::parse_from(raw_args);

    match cli.command {
        SubCmd::Check(args) => cmd_check(args),
        SubCmd::Inspect(args) => cmd_inspect(args),
        SubCmd::Summary(args) => cmd_summary(args),
        SubCmd::Hotspots(args) => cmd_hotspots(args),
        SubCmd::Diff(args) => cmd_diff(args),
    }
}

fn load_and_merge_config(common: &mut CommonArgs) -> Result<Option<HeapGuardFileConfig>> {
    if let Some((_path, cfg)) =
        HeapGuardFileConfig::load(common.config.as_deref(), common.manifest_path.as_deref())?
    {
        common.merge_file_config(&cfg)?;
        return Ok(Some(cfg));
    }
    Ok(None)
}

fn cmd_check(mut args: CheckArgs) -> Result<ExitCode> {
    if let Some(cfg) = load_and_merge_config(&mut args.common)? {
        args.deny_alloc |= cfg.deny_alloc;
        args.no_unknown |= cfg.no_unknown;
        args.ignore_cold |= cfg.ignore_cold;
        for f in cfg.assert_alloc_free {
            if !args.assert_alloc_free.contains(&f) {
                args.assert_alloc_free.push(f);
            }
        }
        for f in cfg.assert_alloc_free_prefix {
            if !args.assert_alloc_free_prefix.contains(&f) {
                args.assert_alloc_free_prefix.push(f);
            }
        }
    }
    let quiet = matches!(args.format, OutputFormat::Json | OutputFormat::Sarif);
    let mut report = execute_analysis(&args.common, quiet)?;
    for c in &mut report.crates {
        c.diagnostics.retain(|d| {
            let unknown = d.category == LintCategory::HeapUnknownEffect;
            !((args.no_unknown && unknown) || (args.ignore_cold && d.cold))
        });
    }
    // The allocation-free status the gates check.
    let ignore_cold = args.ignore_cold;
    let allocation_free = |func: &FunctionReportEntry| {
        func.allocation_free || (ignore_cold && func.hot_allocation_free)
    };

    match args.format {
        OutputFormat::Terminal => {}
        OutputFormat::Summary => {
            println!("\n{}", render_workspace_summary(&report));
        }
        OutputFormat::Json => {
            let json = serde_json::to_string_pretty(&report)?;
            write_or_print(&json, args.output.as_deref())?;
        }
        OutputFormat::Sarif => {
            let sarif = to_sarif(&report);
            let json = serde_json::to_string_pretty(&sarif)?;
            write_or_print(&json, args.output.as_deref())?;
        }
    }

    if let Some(out) = &args.output {
        if matches!(args.format, OutputFormat::Terminal | OutputFormat::Summary) {
            report.write_json(out)?;
        }
    }

    let mut failed = false;

    // Enforce in-source `#[doc(alias = "heapguard::alloc_free")]` / `/// @heapguard:alloc_free` markers
    for c in &report.crates {
        for func in &c.functions {
            if func.asserted_alloc_free && !allocation_free(func) {
                eprintln!(
                    "heapguard: FAILED in-source alloc_free assertion for `{}::{}`:",
                    c.crate_name, func.display_name
                );
                eprintln!("{}", render_effect_card(&c.crate_name, func));
                failed = true;
            }
        }
    }

    // Enforce `--assert-alloc-free` / `--assert-alloc-free-prefix` verification gates
    let queries = args
        .assert_alloc_free
        .iter()
        .map(|q| ("--assert-alloc-free", q, FunctionMatch::Exact))
        .chain(
            args.assert_alloc_free_prefix
                .iter()
                .map(|q| ("--assert-alloc-free-prefix", q, FunctionMatch::Prefix)),
        );
    for (flag, fn_query, mode) in queries {
        let matches = report.find_functions(fn_query, mode);
        if matches.is_empty() {
            eprintln!("heapguard: {flag} `{fn_query}` matched no functions");
            failed = true;
            continue;
        }
        for (crate_name, func) in matches {
            if !allocation_free(func) {
                eprintln!(
                    "heapguard: FAILED allocation-free assertion for `{}::{}`:",
                    crate_name, func.display_name
                );
                eprintln!("{}", render_effect_card(crate_name, func));
                failed = true;
            }
        }
    }

    // Enforce `--deny-alloc` CI gate
    if args.deny_alloc {
        let alloc_diags: usize = report
            .crates
            .iter()
            .flat_map(|c| c.diagnostics.iter())
            .filter(|d| d.category != heapguard_report::LintCategory::HeapDeallocation)
            .count();
        if alloc_diags > 0 {
            eprintln!(
                "heapguard: FAILED --deny-alloc ({alloc_diags} allocation or unknown effect diagnostics)"
            );
            failed = true;
        }
    }

    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn cmd_inspect(mut args: InspectArgs) -> Result<ExitCode> {
    let _ = load_and_merge_config(&mut args.common)?;
    let report = execute_analysis(&args.common, true)?;
    let matches = report.find_functions(&args.query, FunctionMatch::Substring);
    if matches.is_empty() {
        eprintln!("No functions matched `{}`.", args.query);
        return Ok(ExitCode::FAILURE);
    }

    if args.json {
        let entries: Vec<_> = matches
            .iter()
            .map(|(krate, func)| serde_json::json!({ "crate": krate, "function": func }))
            .collect();
        println!("{}", serde_json::to_string_pretty(&entries)?);
    } else {
        for (idx, (crate_name, func)) in matches.iter().enumerate() {
            if idx > 0 {
                println!("--------------------------------------------------------------------------");
            }
            print!("{}", render_effect_card(crate_name, func));
        }
    }

    Ok(ExitCode::SUCCESS)
}

fn cmd_summary(mut args: SummaryArgs) -> Result<ExitCode> {
    let _ = load_and_merge_config(&mut args.common)?;
    let report = execute_analysis(&args.common, true)?;
    print!("{}", render_workspace_summary(&report));
    Ok(ExitCode::SUCCESS)
}

fn cmd_hotspots(mut args: HotspotsArgs) -> Result<ExitCode> {
    let _ = load_and_merge_config(&mut args.common)?;
    let report = execute_analysis(&args.common, true)?;
    print!("{}", render_hotspots(&report, args.top));
    Ok(ExitCode::SUCCESS)
}

fn cmd_diff(args: DiffArgs) -> Result<ExitCode> {
    let before = WorkspaceReport::load_json(&args.before)
        .with_context(|| format!("failed to load baseline report `{}`", args.before.display()))?;
    let after = WorkspaceReport::load_json(&args.after)
        .with_context(|| format!("failed to load candidate report `{}`", args.after.display()))?;
    let diff = diff_reports(&before, &after);

    let output = match args.format {
        DiffFormat::Terminal => render_diff(&diff),
        DiffFormat::Json => serde_json::to_string_pretty(&diff)?,
    };
    write_or_print(&output, args.output.as_deref())?;

    if args.fail_on_regression && diff.has_regressions() {
        eprintln!(
            "heapguard: FAILED --fail-on-regression ({} regression(s) detected)",
            diff.regressions.len()
        );
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

fn execute_analysis(common: &CommonArgs, quiet_compiler: bool) -> Result<WorkspaceReport> {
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
    let metadata = meta_cmd
        .exec()
        .context("failed to run `cargo metadata`")?;

    let default_target_dir;
    let target_dir: &Path = match &common.target_dir {
        Some(dir) => dir.as_path(),
        None => {
            default_target_dir = metadata.target_directory.as_std_path().join("heapguard");
            default_target_dir.as_path()
        }
    };
    let report_dir = target_dir.join("reports");
    let cache_dir = target_dir.join("cache");

    // Clear stale reports from previous runs so the returned WorkspaceReport only includes this run
    if report_dir.exists() {
        let _ = fs::remove_dir_all(&report_dir);
    }
    fs::create_dir_all(&report_dir)?;
    if common.closed_world || matches!(mode, AnalysisMode::Cached | AnalysisMode::Deep) {
        if cache_dir.exists() {
            let _ = fs::remove_dir_all(&cache_dir);
        }
    }
    fs::create_dir_all(&cache_dir)?;

    let selected = select_packages(&metadata, common)?;

    // Invalidate the fingerprints of every workspace member (not only the selected packages) so
    // Cargo re-invokes `dylint-driver` on each member the run compiles, the members it compiles as
    // dependencies included: `reports/` was cleared, and a fresh member would write no report.
    // Third-party dependencies stay cached.
    invalidate_package_fingerprints(&target_dir, &workspace_members(&metadata));

    let pass1_quiet = quiet_compiler || common.closed_world;
    match mode {
        AnalysisMode::Cached => {
            let ordered = topological_order(&metadata, &selected);
            for pkg in &ordered {
                run_cargo_check(
                    &rt,
                    common,
                    &target_dir,
                    &report_dir,
                    Some(&cache_dir),
                    None,
                    &[pkg.spec.as_str()],
                    false,
                    pass1_quiet,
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
                &rt,
                common,
                &target_dir,
                &report_dir,
                pass1_cache,
                None,
                &pkg_refs,
                false,
                pass1_quiet,
            )?;
        }
        AnalysisMode::Deep => {
            let pkg_refs: Vec<&str> = selected.iter().map(|p| p.spec.as_str()).collect();
            run_cargo_check(
                &rt,
                common,
                &target_dir,
                &report_dir,
                Some(&cache_dir),
                None,
                &pkg_refs,
                true,
                pass1_quiet,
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
            let affected_crates: HashSet<String> = caches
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
                    invalidate_package_fingerprints(&target_dir, &affected_pkgs);
                    run_cargo_check(
                        &rt,
                        common,
                        &target_dir,
                        &report_dir,
                        Some(&cache_dir),
                        Some(&cha_path),
                        &all_pkg_refs,
                        deep_mir,
                        quiet_compiler,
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

#[allow(clippy::too_many_arguments)]
fn run_cargo_check(
    rt: &RuntimeEnv,
    common: &CommonArgs,
    target_dir: &Path,
    report_dir: &Path,
    cache_dir: Option<&Path>,
    cha_index_path: Option<&Path>,
    packages: &[&str],
    deep_mir: bool,
    quiet_compiler: bool,
) -> Result<()> {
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
        Ok(env::join_paths(std::iter::once(dir).chain(env::split_paths(&cur)))?)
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
        .env("HEAPGUARD_MAX_DEPTH", common.resolved_max_depth().to_string())
        .env(
            "HEAPGUARD_INCLUDE_UNWIND",
            if common.include_unwind { "1" } else { "0" },
        )
        .env(
            "HEAPGUARD_INCLUDE_DERIVES",
            if common.include_derives { "1" } else { "0" },
        )
        .env("HEAPGUARD_QUIET", if quiet_compiler { "1" } else { "0" });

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
            common.assume_alloc_free.join(","),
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
                && message["level"].as_str().is_some_and(|l| l.starts_with("error"))
            {
                if let Some(rendered) = message["rendered"].as_str() {
                    eprint!("{rendered}");
                }
            }
        }
        bail!("`cargo check` failed with exit code {:?}", output.status.code());
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct SelectedPkg {
    name: String,
    /// Unambiguous Cargo package spec `name@version` so self-referential dev-deps never collide.
    spec: String,
}

fn matches_pkg_fingerprint_prefix(entry_name: &str, pkg_name: &str) -> bool {
    let Some(rest) = entry_name.get(pkg_name.len()..) else {
        return false;
    };
    if !rest.starts_with('-') {
        return false;
    }
    entry_name
        .bytes()
        .zip(pkg_name.bytes())
        .all(|(a, b)| a == b || (b == b'-' && a == b'_'))
}

fn invalidate_package_fingerprints(target_dir: &Path, packages: &[SelectedPkg]) {
    for sub in ["std", "deep"] {
        let debug_dir = target_dir.join(sub).join("debug");
        // Legacy Cargo layout: debug/.fingerprint/<pkg>-*
        let fp_dir = debug_dir.join(".fingerprint");
        if let Ok(entries) = fs::read_dir(&fp_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if packages
                    .iter()
                    .any(|p| matches_pkg_fingerprint_prefix(&name_str, &p.name))
                {
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }
        // Modern Cargo build-dir layout: debug/build/<pkg>/
        let build_dir = debug_dir.join("build");
        for pkg in packages {
            let pkg_dir = build_dir.join(&pkg.name);
            if pkg_dir.exists() {
                let _ = fs::remove_dir_all(&pkg_dir);
            }
            if pkg.name.contains('-') {
                let underscored = pkg.name.replace('-', "_");
                let u_dir = build_dir.join(&underscored);
                if u_dir.exists() {
                    let _ = fs::remove_dir_all(&u_dir);
                }
            }
        }
    }
}

fn select_packages(
    metadata: &cargo_metadata::Metadata,
    common: &CommonArgs,
) -> Result<Vec<SelectedPkg>> {
    let member_ids: HashSet<&PackageId> = metadata.workspace_members.iter().collect();
    if !common.packages.is_empty() {
        let mut out = Vec::new();
        for req in &common.packages {
            if let Some(pkg) = metadata
                .packages
                .iter()
                .find(|p| member_ids.contains(&p.id) && p.name.as_str() == req.as_str())
            {
                out.push(SelectedPkg {
                    name: pkg.name.to_string(),
                    spec: pkg.id.repr.clone(),
                });
            } else {
                out.push(SelectedPkg {
                    name: req.split('@').next().unwrap_or(req).to_owned(),
                    spec: req.clone(),
                });
            }
        }
        return Ok(out);
    }
    Ok(workspace_members(metadata))
}

/// Every workspace member, by name.
fn workspace_members(metadata: &cargo_metadata::Metadata) -> Vec<SelectedPkg> {
    let mut pkgs: Vec<SelectedPkg> = metadata
        .workspace_packages()
        .into_iter()
        .map(|p| SelectedPkg {
            name: p.name.to_string(),
            spec: p.id.repr.clone(),
        })
        .collect();
    pkgs.sort_by(|a, b| a.name.cmp(&b.name));
    pkgs
}

/// Topologically sort selected workspace packages (dependencies before dependents) so `--mode cached`
/// populates upstream summary caches before analyzing downstream crates!
fn topological_order(
    metadata: &cargo_metadata::Metadata,
    selected: &[SelectedPkg],
) -> Vec<SelectedPkg> {
    let selected_map: HashMap<&str, &SelectedPkg> =
        selected.iter().map(|p| (p.name.as_str(), p)).collect();
    let member_ids: HashSet<&PackageId> = metadata.workspace_members.iter().collect();
    let mut id_to_pkg: HashMap<&PackageId, &SelectedPkg> = HashMap::new();

    for pkg in &metadata.packages {
        if member_ids.contains(&pkg.id) {
            if let Some(&sel) = selected_map.get(pkg.name.as_str()) {
                id_to_pkg.insert(&pkg.id, sel);
            }
        }
    }

    let mut in_degree: HashMap<&PackageId, usize> = HashMap::new();
    let mut dependents: HashMap<&PackageId, Vec<&PackageId>> = HashMap::new();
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

    let mut queue: VecDeque<&PackageId> = in_degree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(&id, _)| id)
        .collect();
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

/// The nightly toolchain the analysis runs on: `HEAPGUARD_TOOLCHAIN`, else the toolchain the
/// `heapguard_lint@<toolchain>` library installed next to this executable was built for (the lint
/// only loads into that exact `rustc_driver`), else `nightly`.
fn requested_toolchain() -> String {
    if let Ok(tc) = env::var("HEAPGUARD_TOOLCHAIN") {
        return tc;
    }
    let prefix = format!("{}heapguard_lint@", env::consts::DLL_PREFIX);
    let installed = env::current_exe().ok().and_then(|exe| {
        fs::read_dir(exe.parent()?).ok()?.flatten().find_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            Some(name.strip_prefix(&prefix)?.strip_suffix(env::consts::DLL_SUFFIX)?.to_owned())
        })
    });
    installed.unwrap_or_else(|| "nightly".to_owned())
}

fn discover_runtime(common: &CommonArgs) -> Result<RuntimeEnv> {
    let requested = requested_toolchain();
    let rustc_out = Command::new("rustup")
        .args(["which", "rustc", "--toolchain", &requested])
        .output()
        .with_context(|| format!("failed to run `rustup which rustc --toolchain {requested}`"))?;
    if !rustc_out.status.success() {
        bail!("toolchain `{requested}` not found; install it with the `rustc-dev` component");
    }
    let rustc_path = PathBuf::from(String::from_utf8_lossy(&rustc_out.stdout).trim());
    let toolchain_bin = rustc_path
        .parent()
        .ok_or_else(|| anyhow!("could not determine nightly toolchain bin directory"))?
        .to_path_buf();

    let toolchain = toolchain_bin
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("could not determine nightly toolchain name"))?
        .to_owned();

    let driver_path = match &common.driver {
        Some(p) => p.clone(),
        None => find_driver(&toolchain)?,
    };

    let lint_lib_path = match &common.lint_lib {
        Some(p) => p.clone(),
        None => find_lint_library(&toolchain)?,
    };

    Ok(RuntimeEnv {
        toolchain,
        toolchain_bin,
        driver_path,
        lint_lib_path,
    })
}

fn find_lint_library(toolchain: &str) -> Result<PathBuf> {
    if let Some(env_path) = env::var_os("HEAPGUARD_LINT_LIB") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Ok(p);
        }
    }

    let dll_prefix = env::consts::DLL_PREFIX;
    let dll_suffix = env::consts::DLL_SUFFIX;
    let file_name = format!("{dll_prefix}heapguard_lint@{toolchain}{dll_suffix}");

    let mut candidates = Vec::new();
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(&file_name));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join("release").join(&file_name));
                candidates.push(parent.join("debug").join(&file_name));
            }
        }
    }
    if let Some(ws_root) = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
    {
        candidates.push(ws_root.join("target").join("release").join(&file_name));
        candidates.push(ws_root.join("target").join("debug").join(&file_name));
    }
    if let Ok(cwd) = env::current_dir() {
        candidates.push(cwd.join("target").join("release").join(&file_name));
        candidates.push(cwd.join("target").join("debug").join(&file_name));
    }

    for c in &candidates {
        if c.is_file() {
            return Ok(c.clone());
        }
    }

    bail!(
        "could not find `{file_name}` (searched {}). Build it with `cargo build --release -p heapguard_lint` or pass `--lint-lib <path>`.",
        candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
}

/// The Dylint driver: the `dylint-driver` built beside this executable (a workspace build of
/// heapguard, whose `heapguard-driver` package builds it for the same toolchain), else the one that
/// `install.ps1`/`install.sh` install in `~/.dylint_drivers/<toolchain>/`.
fn find_driver(toolchain: &str) -> Result<PathBuf> {
    let sibling = env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(format!("dylint-driver{}", env::consts::EXE_SUFFIX))));
    if let Some(sibling) = sibling.filter(|p| p.is_file()) {
        return Ok(sibling);
    }
    let home = env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("could not locate user home directory"))?;
    let installed = home.join(".dylint_drivers").join(toolchain).join("dylint-driver");
    if !installed.exists() {
        bail!(
            "dylint-driver not found at `{}`. Run `install.ps1` (Windows) or `install.sh` of heapguard, or pass `--driver <path>`.",
            installed.display()
        );
    }
    Ok(installed)
}

fn load_all_caches(cache_dir: &Path) -> Vec<CrateSummaryCache> {
    let mut caches = Vec::new();
    if let Ok(entries) = fs::read_dir(cache_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Ok(cache) = CrateSummaryCache::load_json(&path) {
                    caches.push(cache);
                }
            }
        }
    }
    caches
}

fn write_or_print(content: &str, path: Option<&Path>) -> Result<()> {
    if let Some(p) = path {
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::write(p, content)?;
    } else {
        println!("{content}");
    }
    Ok(())
}
