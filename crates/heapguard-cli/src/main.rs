//! `cargo heapguard`: runs the HeapGuard lint over a crate or workspace with Dylint, and checks,
//! summarizes, inspects and compares its reports.

mod analysis;
mod args;
mod cargo_output;
mod config;
mod doctor;
mod packages;
mod runtime;

use analysis::execute_analysis;
use anyhow::{Context, Result};
use args::{
    CheckArgs, CommonArgs, DiffArgs, DoctorArgs, FilterArgs, HotspotsArgs, InspectArgs, SummaryArgs,
};
use clap::{Parser, Subcommand, ValueEnum};
use config::HeapGuardFileConfig;
use doctor::cmd_doctor;
use heapguard_report::{
    CrateId, CrateReport, DiagnosticFilter, FunctionMatch, FunctionReportEntry, WorkspaceReport,
    conditions_phrase, contracts_phrase, diff_reports, hotspots, render_diff, render_effect_card,
    render_hotspots, render_workspace_summary, to_sarif,
};
use packages::{CACHED_TARGET_SUBDIR, DEEP_TARGET_SUBDIR, STD_TARGET_SUBDIR};
use rustc_hash::FxHashSet;
use serde::Deserialize;
use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

/// The version of this executable: the package version, and in a build from a git checkout the
/// hash and the date of its commit (`build.rs`).
pub(crate) const VERSION: &str = env!("HEAPGUARD_VERSION");

/// HeapGuard: interprocedural heap-allocation effect analyzer for Rust.
#[derive(Parser, Debug)]
#[command(
    name = "cargo-heapguard",
    bin_name = "cargo heapguard",
    version = VERSION,
    about
)]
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
    /// Check the installation: resolve the toolchain, the lint library and the Dylint driver as an
    /// analysis does, and report each. Fails when one does not resolve.
    Doctor(DoctorArgs),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AnalysisMode {
    /// Local MIR + available upstream MIR + stdlib semantic models.
    Fast,
    /// Summaries of every crate in dependency order: the workspace crates in each run, each
    /// dependency once per build of it.
    Cached,
    /// Rebuild with `-Zalways-encode-mir` for deep interprocedural coverage across dependencies.
    Deep,
}

impl AnalysisMode {
    /// The mode of a run without `--mode` and without `mode` in `heapguard.toml`.
    pub(crate) const DEFAULT: Self = Self::Cached;

    /// True if the `cargo check` runs read and write summary caches: `cached` and `deep` load the
    /// summaries of the crates that they checked before, and `--closed-world` builds its index of
    /// trait implementations from them.
    pub(crate) const fn uses_summary_caches(self, closed_world: bool) -> bool {
        closed_world || matches!(self, Self::Cached | Self::Deep)
    }

    /// True if the runs build with `-Zalways-encode-mir`, which encodes the MIR of every
    /// dependency.
    pub(crate) const fn encodes_all_mir(self) -> bool {
        matches!(self, Self::Deep)
    }

    /// True if the driver compiles every crate and each dependency writes its summaries beside
    /// its build artifacts, which the crates that use it read.
    pub(crate) const fn summarizes_dependencies(self) -> bool {
        matches!(self, Self::Cached)
    }

    /// True if the walk reads MIR that Cargo compiles outside the Dylint driver: that of the
    /// dependencies in `fast` and `deep`. The driver compiles the crates that it analyzes without
    /// MIR inlining, so the runs build those dependencies without it too: the MIR inliner of an
    /// optimized profile would erase the calls that the models describe (`LazyLock::force`).
    pub(crate) const fn reads_dependency_mir(self) -> bool {
        !self.summarizes_dependencies()
    }

    /// The subdirectory of HeapGuard's target directory that the runs build in, one per mode:
    /// `-Zalways-encode-mir` changes the fingerprint of every crate, and the dependencies that
    /// `cached` builds hold their summaries, which a build of another mode would not write but
    /// keep as fresh.
    pub(crate) const fn target_subdir(self) -> &'static str {
        match self {
            Self::Fast => STD_TARGET_SUBDIR,
            Self::Cached => CACHED_TARGET_SUBDIR,
            Self::Deep => DEEP_TARGET_SUBDIR,
        }
    }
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

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum HotspotsFormat {
    /// Human-readable terminal table.
    Terminal,
    /// A JSON array of the ranked functions (`Hotspot`).
    Json,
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
        SubCmd::Diff(args) => cmd_diff(&args),
        SubCmd::Doctor(args) => cmd_doctor(&args),
    }
}

/// The `heapguard.toml` of a command: `--config`, else the one beside the manifest.
fn load_file_config(common: &CommonArgs) -> Result<Option<HeapGuardFileConfig>> {
    HeapGuardFileConfig::load(common.config.as_deref(), common.manifest_path.as_deref())
}

fn cmd_check(mut args: CheckArgs) -> Result<ExitCode> {
    if let Some(cfg) = load_file_config(&args.common)? {
        args.merge_file_config(cfg);
    }
    let filter = args.filter.diagnostic_filter();
    let quiet = matches!(args.format, OutputFormat::Json | OutputFormat::Sarif);
    let report = execute_analysis(&args.common, filter, quiet)?;

    match args.format {
        OutputFormat::Terminal => {}
        OutputFormat::Summary => {
            println!(
                "\n{}",
                render_workspace_summary(&report, filter.ignore_cold)
            );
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

    if let Some(out) = &args.output
        && matches!(args.format, OutputFormat::Terminal | OutputFormat::Summary)
    {
        report.save_json(out)?;
    }

    let mut failed = false;

    // Enforce in-source `#[doc(alias = "heapguard::alloc_free")]` / `/// @heapguard:alloc_free`
    // markers, with the rules of `--assert-alloc-free`.
    let mut reported = FxHashSet::default();
    for c in &report.crates {
        for func in c.functions.iter().filter(|f| f.asserted_alloc_free) {
            if !holds_alloc_free(
                &report,
                "in-source alloc_free assertion",
                c,
                func,
                AllocFreeGate {
                    ignore_cold: filter.ignore_cold,
                    deny_foreign_alloc: args.deny_foreign_alloc,
                },
                &mut reported,
            ) {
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
        let mut reported = FxHashSet::default();
        for (krate, func) in matches {
            if !holds_alloc_free(
                &report,
                "allocation-free assertion",
                krate,
                func,
                AllocFreeGate {
                    ignore_cold: filter.ignore_cold,
                    deny_foreign_alloc: args.deny_foreign_alloc,
                },
                &mut reported,
            ) {
                failed = true;
            }
        }
    }

    // The contracts hold for the impls of the workspace.
    for (violation, _) in report
        .contract_violations()
        .into_iter()
        .filter(|&(_, in_workspace)| in_workspace)
    {
        eprint!(
            "heapguard: FAILED contract in `{}`: {}",
            violation.crate_name,
            violation.render()
        );
        failed = true;
    }

    // Enforce `--deny-alloc` CI gate
    if args.deny_alloc {
        let alloc_diags: usize = report
            .crates
            .iter()
            .flat_map(|c| c.diagnostics.iter())
            .filter(|d| d.diagnostic.category.blocks_deny_alloc())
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

/// What an allocation-free assertion requires of a function.
#[derive(Debug, Clone, Copy)]
struct AllocFreeGate {
    /// Cold effects do not count (`--ignore-cold`).
    ignore_cold: bool,
    /// An allocation of a foreign allocator counts (`--deny-foreign-alloc`).
    deny_foreign_alloc: bool,
}

impl AllocFreeGate {
    /// Whether `func` passes the assertion: it is allocation-free, and allocates from no foreign
    /// allocator when those count.
    const fn passes(self, func: &FunctionReportEntry) -> bool {
        func.is_allocation_free(self.ignore_cold)
            && !(self.deny_foreign_alloc && func.allocates_from_foreign_allocator())
    }

    /// Whether `func` passes the assertion when its conditions do not allocate: allocation-free
    /// under its conditions, and allocates from no foreign allocator when those count.
    const fn passes_if_conditions(self, func: &FunctionReportEntry) -> bool {
        func.is_allocation_free_if_conditions(self.ignore_cold)
            && !(self.deny_foreign_alloc && func.allocates_from_foreign_allocator())
    }
}

/// Checks one function of `krate` that an allocation-free assertion (`--assert-alloc-free`, its
/// prefix form or an in-source marker) names under `gate`, and prints the effect card of each
/// failure once (`reported`, by crate and function key), after the name of the `assertion`; false
/// if it may allocate, is unknown, or allocates from a foreign allocator that `gate` denies. A
/// generic function that passes under its conditions holds when each monomorphic instance of it
/// that the workspace analyzed passes ([`WorkspaceReport::instances_of`]); it prints its
/// conditions. An allocation-free function that rests on trait contracts prints them.
fn holds_alloc_free<'a>(
    report: &'a WorkspaceReport,
    assertion: &str,
    krate: &'a CrateReport,
    func: &'a FunctionReportEntry,
    gate: AllocFreeGate,
    reported: &mut FxHashSet<(CrateId<'a>, &'a str)>,
) -> bool {
    if gate.passes(func) {
        if !func.contracts.is_empty() {
            eprintln!(
                "heapguard: `{}::{}` is allocation-free under {}",
                report.crate_label(krate),
                func.key,
                contracts_phrase(&func.contracts)
            );
        }
        return true;
    }
    let label = report.crate_label(krate);
    if !gate.passes_if_conditions(func) {
        if reported.insert((krate.id(), &func.key)) {
            eprintln!("heapguard: FAILED {assertion} for `{label}::{}`:", func.key);
            eprintln!("{}", render_effect_card(&label, func));
        }
        return false;
    }
    let conditions = conditions_phrase(func.checked_conditions(gate.ignore_cold));
    let instances = report.instances_of(func);
    let failing: Vec<_> = instances
        .iter()
        .filter(|(_, instance)| !gate.passes(instance))
        .collect();
    if failing.is_empty() {
        eprintln!(
            "heapguard: `{label}::{}` is allocation-free if {conditions}",
            func.key
        );
        return true;
    }
    eprintln!(
        "heapguard: FAILED {assertion} for `{label}::{}`: it is allocation-free if {conditions}, \
         and {} of its {} analyzed instances may allocate or are unknown:",
        func.key,
        failing.len(),
        instances.len()
    );
    for &&(instance_crate, instance) in &failing {
        if reported.insert((instance_crate.id(), &instance.key)) {
            eprintln!(
                "{}",
                render_effect_card(&report.crate_label(instance_crate), instance)
            );
        }
    }
    false
}

/// Runs the analysis of a command without diagnostics on the terminal, with the options of the
/// command line and of `heapguard.toml`: only that one sets the filter of such a command.
fn run_quiet_analysis(common: &mut CommonArgs) -> Result<(DiagnosticFilter, WorkspaceReport)> {
    let mut filter = FilterArgs::default();
    if let Some(cfg) = load_file_config(common)? {
        filter.merge_file_config(&cfg);
        common.merge_file_config(cfg);
    }
    let filter = filter.diagnostic_filter();
    let report = execute_analysis(common, filter, true)?;
    Ok((filter, report))
}

fn cmd_inspect(mut args: InspectArgs) -> Result<ExitCode> {
    let (_, report) = run_quiet_analysis(&mut args.common)?;
    let matches = report.find_functions(&args.query, FunctionMatch::Substring);
    if matches.is_empty() {
        eprintln!("No functions matched `{}`.", args.query);
        return Ok(ExitCode::FAILURE);
    }

    if args.json {
        let entries: Vec<_> = matches
            .iter()
            .map(|(krate, func)| {
                serde_json::json!({
                    "crate": krate.crate_name,
                    "package": krate.package,
                    "target_kind": krate.target_kind,
                    "is_bin": krate.is_bin,
                    "function": func,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&entries)?);
    } else {
        for (idx, (krate, func)) in matches.iter().enumerate() {
            if idx > 0 {
                println!(
                    "--------------------------------------------------------------------------"
                );
            }
            print!("{}", render_effect_card(&report.crate_label(krate), func));
        }
    }

    Ok(ExitCode::SUCCESS)
}

fn cmd_summary(mut args: SummaryArgs) -> Result<ExitCode> {
    let (filter, report) = run_quiet_analysis(&mut args.common)?;
    print!("{}", render_workspace_summary(&report, filter.ignore_cold));
    Ok(ExitCode::SUCCESS)
}

fn cmd_hotspots(mut args: HotspotsArgs) -> Result<ExitCode> {
    let (_, report) = run_quiet_analysis(&mut args.common)?;
    let output = match args.format {
        HotspotsFormat::Terminal => render_hotspots(&report, args.top),
        HotspotsFormat::Json => serde_json::to_string_pretty(&hotspots(&report, args.top))?,
    };
    // `write_or_print` ends the output on stdout with a newline: that of the table goes.
    write_or_print(output.trim_end(), args.output.as_deref())?;
    Ok(ExitCode::SUCCESS)
}

fn cmd_diff(args: &DiffArgs) -> Result<ExitCode> {
    let before = WorkspaceReport::load_json(&args.before)
        .with_context(|| format!("failed to load baseline report `{}`", args.before.display()))?;
    let after = WorkspaceReport::load_json(&args.after)
        .with_context(|| format!("failed to load candidate report `{}`", args.after.display()))?;
    let diff = diff_reports(&before, &after)?;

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

fn write_or_print(content: &str, path: Option<&Path>) -> Result<()> {
    if let Some(p) = path {
        if let Some(parent) = p.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(p, content)?;
    } else {
        println!("{content}");
    }
    Ok(())
}
