//! The command-line arguments of each subcommand.

use crate::config::HeapGuardFileConfig;
use crate::{AnalysisMode, DiffFormat, OutputFormat};
use clap::Args;
use heapguard_report::{DEFAULT_MAX_CALL_DEPTH, DEFAULT_MAX_FN_TARGETS};
use std::path::PathBuf;

/// Appends items from `items` into `dst` without introducing duplicates.
pub(crate) fn extend_unique(dst: &mut Vec<String>, items: impl IntoIterator<Item = String>) {
    for item in items {
        if !dst.contains(&item) {
            dst.push(item);
        }
    }
}

#[derive(Args, Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each bool is an independent command-line flag"
)]
pub(crate) struct CommonArgs {
    /// Analysis mode (`fast`, `cached`, or `deep`). Defaults to `cached` (or `heapguard.toml`).
    #[arg(long, value_enum)]
    pub(crate) mode: Option<AnalysisMode>,

    /// Path to target `Cargo.toml`.
    #[arg(long)]
    pub(crate) manifest_path: Option<PathBuf>,

    /// Explicit path to a `heapguard.toml` configuration file (auto-discovered if omitted).
    #[arg(long)]
    pub(crate) config: Option<PathBuf>,

    /// Analyze only specific package(s) in the workspace.
    #[arg(short = 'p', long = "package")]
    pub(crate) packages: Vec<String>,

    /// Analyze all packages in the workspace.
    #[arg(long)]
    pub(crate) workspace: bool,

    /// Space or comma separated list of Cargo features to activate.
    #[arg(short = 'F', long = "features")]
    pub(crate) features: Vec<String>,

    /// Activate all available Cargo features.
    #[arg(long)]
    pub(crate) all_features: bool,

    /// Do not activate the `default` Cargo feature.
    #[arg(long)]
    pub(crate) no_default_features: bool,

    /// Check only the package's library target.
    #[arg(long)]
    pub(crate) lib: bool,

    /// Check all binary targets.
    #[arg(long)]
    pub(crate) bins: bool,

    /// Check all test targets.
    #[arg(long)]
    pub(crate) tests: bool,

    /// Check all example targets.
    #[arg(long)]
    pub(crate) examples: bool,

    /// The Cargo profile to analyze (`dev` by default, or `heapguard.toml`). `release` analyzes
    /// the code that ships: `cfg(debug_assertions)` code is left out.
    #[arg(long)]
    pub(crate) profile: Option<String>,

    /// Include compiler-generated `#[derive(...)]` macro implementations in diagnostics.
    #[arg(long)]
    pub(crate) include_derives: bool,

    /// Include panic/unwind cleanup paths.
    #[arg(long)]
    pub(crate) include_unwind: bool,

    /// Maximum interprocedural call depth (defaults to 32 or `heapguard.toml`).
    #[arg(long)]
    pub(crate) max_depth: Option<usize>,

    /// The number of functions that one value may point to (defaults to 64 or
    /// `heapguard.toml`): a call through a function pointer of a larger table stays unknown.
    #[arg(long)]
    pub(crate) max_fn_targets: Option<usize>,

    /// Additional custom allocator function path(s) to treat as Layer 1 terminals.
    #[arg(long = "custom-allocator")]
    pub(crate) custom_allocators: Vec<String>,

    /// Callees trusted as allocation-free: a function path or symbol, one generic instance as
    /// witnesses name it, or either with `@caller::path` or `@file.rs:LINE` for one call site.
    #[arg(long = "assume-alloc-free")]
    pub(crate) assume_alloc_free: Vec<String>,

    /// Enable opt-in workspace closed-world Class Hierarchy Analysis (CHA) to resolve
    /// cross-crate `dyn Trait` calls across all concrete implementations in the workspace. Only
    /// the traits that a workspace member defines are closed; the traits of dependencies stay
    /// open, as crates outside the workspace may implement them.
    #[arg(long)]
    pub(crate) closed_world: bool,

    /// Trait path prefix(es) to keep open (unresolved) even under `--closed-world`
    /// (e.g., dynamic plugin / SDK boundary traits).
    #[arg(long = "open-trait")]
    pub(crate) open_traits: Vec<String>,

    /// Explicit path to the `heapguard_lint` dynamic library.
    #[arg(long)]
    pub(crate) lint_lib: Option<PathBuf>,

    /// Explicit path to `dylint-driver`.
    #[arg(long)]
    pub(crate) driver: Option<PathBuf>,

    /// Target directory used for isolated HeapGuard analysis builds.
    #[arg(long)]
    pub(crate) target_dir: Option<PathBuf>,
}

impl CommonArgs {
    pub(crate) fn resolved_mode(&self) -> AnalysisMode {
        self.mode.unwrap_or(AnalysisMode::DEFAULT)
    }

    pub(crate) fn resolved_max_depth(&self) -> usize {
        self.max_depth.unwrap_or(DEFAULT_MAX_CALL_DEPTH)
    }

    pub(crate) fn resolved_max_fn_targets(&self) -> usize {
        self.max_fn_targets.unwrap_or(DEFAULT_MAX_FN_TARGETS)
    }

    /// The directory of the analyzed profile under a target directory, as Cargo names it:
    /// `debug` for `dev` and `test`, `release` for `release` and `bench`, else the profile name.
    pub(crate) fn profile_dir(&self) -> &str {
        match self.profile.as_deref() {
            None | Some("dev" | "test") => "debug",
            Some("release" | "bench") => "release",
            Some(other) => other,
        }
    }

    pub(crate) fn merge_file_config(&mut self, cfg: &HeapGuardFileConfig) {
        if self.mode.is_none() {
            self.mode = cfg.mode;
        }
        if self.max_depth.is_none() {
            self.max_depth = cfg.max_depth;
        }
        if self.max_fn_targets.is_none() {
            self.max_fn_targets = cfg.max_fn_targets;
        }
        if self.profile.is_none() {
            self.profile.clone_from(&cfg.profile);
        }
        self.closed_world |= cfg.closed_world;
        self.include_derives |= cfg.include_derives;
        self.include_unwind |= cfg.include_unwind;
        self.all_features |= cfg.all_features;
        self.no_default_features |= cfg.no_default_features;
        extend_unique(&mut self.features, cfg.features.iter().cloned());
        extend_unique(
            &mut self.custom_allocators,
            cfg.custom_allocators.iter().cloned(),
        );
        extend_unique(
            &mut self.assume_alloc_free,
            cfg.assume_alloc_free.iter().cloned(),
        );
        extend_unique(&mut self.open_traits, cfg.open_traits.iter().cloned());
    }
}

#[derive(Args, Debug)]
pub(crate) struct CheckArgs {
    #[command(flatten)]
    pub(crate) common: CommonArgs,

    /// Output format (`terminal`, `summary`, `json`, or `sarif`).
    #[arg(long, value_enum, default_value_t = OutputFormat::Terminal)]
    pub(crate) format: OutputFormat,

    /// Write structured JSON or SARIF output to this file instead of stdout.
    #[arg(short = 'o', long)]
    pub(crate) output: Option<PathBuf>,

    /// Fail with a non-zero exit code if the named function allocates or has unknown effects. The
    /// name is the whole path of the function as the report shows it (`parser::Frame::decode`,
    /// `<Heap as Source>::size`), optionally after its crate name, with or without its generic
    /// arguments.
    #[arg(long = "assert-alloc-free", value_name = "PATH")]
    pub(crate) assert_alloc_free: Vec<String>,

    /// Like `--assert-alloc-free`, for every function whose path is PREFIX or starts with
    /// `PREFIX::` (all the functions of a module or a type).
    #[arg(long = "assert-alloc-free-prefix", value_name = "PREFIX")]
    pub(crate) assert_alloc_free_prefix: Vec<String>,

    /// Fail with a non-zero exit code if any allocation diagnostic is emitted.
    #[arg(long)]
    pub(crate) deny_alloc: bool,

    /// Exclude `heap_unknown_effect` diagnostics from reports and `--deny-alloc` gates.
    #[arg(long)]
    pub(crate) no_unknown: bool,

    /// Leave out cold effects: those that run only on the way to a panic or an `Err` return
    /// (`return Err(..)`, `?`, `map_err`/`ok_or_else` closures), or in a `#[cold]` function of a
    /// non-standard crate. They drop out of the report, `--deny-alloc` and the allocation-free
    /// assertions.
    #[arg(long)]
    pub(crate) ignore_cold: bool,
}

#[derive(Args, Debug)]
pub(crate) struct InspectArgs {
    /// Function name or path substring to inspect (e.g., `decode_instruction`).
    pub(crate) query: String,

    #[command(flatten)]
    pub(crate) common: CommonArgs,

    /// Emit raw JSON for matching function entries instead of formatted effect cards.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Args, Debug)]
pub(crate) struct SummaryArgs {
    #[command(flatten)]
    pub(crate) common: CommonArgs,
}

#[derive(Args, Debug)]
pub(crate) struct HotspotsArgs {
    /// Maximum number of functions to display.
    #[arg(long, default_value_t = 20)]
    pub(crate) top: usize,

    #[command(flatten)]
    pub(crate) common: CommonArgs,
}

#[derive(Args, Debug)]
pub(crate) struct DiffArgs {
    /// Baseline JSON report (`cargo heapguard check --format json -o before.json`).
    pub(crate) before: PathBuf,

    /// Candidate JSON report (`cargo heapguard check --format json -o after.json`).
    pub(crate) after: PathBuf,

    /// Output format (`terminal` or `json`).
    #[arg(long, value_enum, default_value_t = DiffFormat::Terminal)]
    pub(crate) format: DiffFormat,

    /// Write diff output to a file instead of stdout.
    #[arg(short = 'o', long)]
    pub(crate) output: Option<PathBuf>,

    /// Exit with a non-zero exit code if any function regressed (became allocating/unknown or gained allocation sites).
    #[arg(long)]
    pub(crate) fail_on_regression: bool,
}
