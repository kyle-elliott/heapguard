//! `cargo heapguard`: runs the HeapGuard lint over a crate or workspace with Dylint, and checks,
//! summarizes, inspects and compares its reports.

mod analysis;
mod args;
mod config;
mod packages;
mod runtime;

use analysis::execute_analysis;
use anyhow::{Context, Result};
use args::{CheckArgs, CommonArgs, DiffArgs, HotspotsArgs, InspectArgs, SummaryArgs};
use clap::{Parser, Subcommand, ValueEnum};
use config::HeapGuardFileConfig;
use heapguard_report::{
    FunctionMatch, FunctionReportEntry, LintCategory, WorkspaceReport, diff_reports, render_diff,
    render_effect_card, render_hotspots, render_workspace_summary, to_sarif,
};
use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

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

    if let Some(out) = &args.output
        && matches!(args.format, OutputFormat::Terminal | OutputFormat::Summary)
    {
        report.write_json(out)?;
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
                println!(
                    "--------------------------------------------------------------------------"
                );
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

fn cmd_diff(args: &DiffArgs) -> Result<ExitCode> {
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
