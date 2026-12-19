//! The command-line arguments of each subcommand.

use crate::config::HeapGuardFileConfig;
use crate::{AnalysisMode, DiffFormat, HotspotsFormat, OutputFormat};
use clap::{Args, ValueEnum};
use heapguard_analysis::{Contract, DEFAULT_MAX_CONDITIONS};
use heapguard_report::{
    DEFAULT_MAX_FN_TARGETS, DEFAULT_MAX_RECURSION, DEFAULT_MAX_SPECIALIZATIONS, DiagnosticFilter,
};
use std::fmt::Display;
use std::mem;
use std::path::PathBuf;

/// The Cargo profile of a run without `--profile` and without `profile` in `heapguard.toml`:
/// the one `cargo check` builds when it gets no `--profile`.
pub(crate) const DEFAULT_PROFILE: &str = "dev";

/// The help of an option that `heapguard.toml` can also set: `text`, then the default that holds
/// when neither sets it.
fn help_with_default(text: &str, default: impl Display) -> String {
    format!("{text} ({default} by default, or `heapguard.toml`)")
}

/// The help of `--mode`, with [`AnalysisMode::DEFAULT`] as the command line names it.
fn mode_help() -> String {
    let default = AnalysisMode::DEFAULT
        .to_possible_value()
        .expect("`AnalysisMode` skips no variant");
    help_with_default("Analysis mode", format_args!("`{}`", default.get_name()))
}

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
    #[arg(long, value_enum, help = mode_help())]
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

    #[arg(long, help = help_with_default(
        "The Cargo profile to analyze: `release` analyzes the code that ships, without its \
         `cfg(debug_assertions)` code",
        format_args!("`{DEFAULT_PROFILE}`"),
    ))]
    pub(crate) profile: Option<String>,

    #[arg(long, value_name = "TRIPLE", help = help_with_default(
        "The target to analyze, as `cargo check --target` takes it: its `cfg` code and its \
         standard library, which `rustup target add` installs for the pinned toolchain",
        "the host",
    ))]
    pub(crate) target: Option<String>,

    /// Include compiler-generated `#[derive(...)]` macro implementations in diagnostics.
    #[arg(long)]
    pub(crate) include_derives: bool,

    /// Include panic/unwind cleanup paths.
    #[arg(long)]
    pub(crate) include_unwind: bool,

    #[arg(long, help = help_with_default(
        "The most times that one function may recur on a call chain with larger generic \
         arguments (a polymorphic recursion, `f::<T>` calling `f::<Vec<T>>`): a call past it \
         stays unknown",
        DEFAULT_MAX_RECURSION,
    ))]
    pub(crate) max_recursion: Option<usize>,

    #[arg(long, help = help_with_default(
        "The number of functions that one value may point to: a call through a function pointer \
         of a larger table stays unknown",
        DEFAULT_MAX_FN_TARGETS,
    ))]
    pub(crate) max_fn_targets: Option<usize>,

    #[arg(long, help = help_with_default(
        "The most conditions of one generic function, the calls through its type parameters that \
         each instance resolves: a function with more is unknown",
        DEFAULT_MAX_CONDITIONS,
    ))]
    pub(crate) max_conditions: Option<usize>,

    #[arg(long, help = help_with_default(
        "The most specializations of one function for the function pointers and `dyn` types \
         that its callers pass: a call past it walks the function without them",
        DEFAULT_MAX_SPECIALIZATIONS,
    ))]
    pub(crate) max_specializations: Option<usize>,

    /// Additional custom allocator function path(s) to treat as Layer 1 terminals.
    #[arg(long = "custom-allocator")]
    pub(crate) custom_allocators: Vec<String>,

    /// Callees trusted as allocation-free: a function path or symbol, one generic instance as
    /// witnesses name it, or either with `@caller::path` or `@file.rs:LINE` for one call site.
    #[arg(long = "assume-alloc-free")]
    pub(crate) assume_alloc_free: Vec<String>,

    /// Trait contract(s): every impl of the trait method, or of each method of a trait, has the
    /// effect, `alloc-free` or `may-allocate`, and a `dyn` call of the method that nothing else
    /// resolves takes it in place of an unknown (`log::Log::log=alloc-free`,
    /// `tracing_core::Subscriber=alloc-free`). The impls that the run analyzes are checked
    /// against it.
    #[arg(long = "contract", value_name = "METHOD=EFFECT", value_parser = Contract::parse)]
    pub(crate) contracts: Vec<Contract>,

    /// Enable opt-in workspace closed-world Class Hierarchy Analysis (CHA) to resolve
    /// cross-crate `dyn Trait` calls across all concrete implementations in the workspace. Only
    /// the traits that a workspace member defines are closed; the traits of dependencies stay
    /// open, as crates outside the workspace may implement them.
    #[arg(long)]
    pub(crate) closed_world: bool,

    /// Trait path(s) to keep open (unresolved) even under `--closed-world`, such as the traits of
    /// a plugin or SDK boundary. The path matches whole `::` segments anywhere in the path of a
    /// trait method: `Codec` keeps every method of `codec::Codec` and of `plugin::Codec` open but
    /// none of `Codecs`, and `Codec::encode` keeps only that method open.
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

    pub(crate) fn resolved_max_recursion(&self) -> usize {
        self.max_recursion.unwrap_or(DEFAULT_MAX_RECURSION)
    }

    pub(crate) fn resolved_max_fn_targets(&self) -> usize {
        self.max_fn_targets.unwrap_or(DEFAULT_MAX_FN_TARGETS)
    }

    pub(crate) fn resolved_max_conditions(&self) -> usize {
        self.max_conditions.unwrap_or(DEFAULT_MAX_CONDITIONS)
    }

    pub(crate) fn resolved_max_specializations(&self) -> usize {
        self.max_specializations
            .unwrap_or(DEFAULT_MAX_SPECIALIZATIONS)
    }

    /// The directory of the analyzed profile under a target directory, as Cargo names it:
    /// `debug` for `dev` and `test`, `release` for `release` and `bench`, else the profile name.
    pub(crate) fn profile_dir(&self) -> &str {
        match self.profile.as_deref().unwrap_or(DEFAULT_PROFILE) {
            "dev" | "test" => "debug",
            "release" | "bench" => "release",
            other => other,
        }
    }

    /// Merges the options of `heapguard.toml` that every command has; the command line takes
    /// precedence, and the lists add up.
    pub(crate) fn merge_file_config(&mut self, cfg: HeapGuardFileConfig) {
        if self.mode.is_none() {
            self.mode = cfg.mode;
        }
        if self.max_recursion.is_none() {
            self.max_recursion = cfg.max_recursion;
        }
        if self.max_fn_targets.is_none() {
            self.max_fn_targets = cfg.max_fn_targets;
        }
        if self.max_conditions.is_none() {
            self.max_conditions = cfg.max_conditions;
        }
        if self.max_specializations.is_none() {
            self.max_specializations = cfg.max_specializations;
        }
        if self.profile.is_none() {
            self.profile = cfg.profile;
        }
        if self.target.is_none() {
            self.target = cfg.target;
        }
        self.closed_world |= cfg.closed_world;
        self.include_derives |= cfg.include_derives;
        self.include_unwind |= cfg.include_unwind;
        self.all_features |= cfg.all_features;
        self.no_default_features |= cfg.no_default_features;
        extend_unique(&mut self.features, cfg.features);
        extend_unique(&mut self.custom_allocators, cfg.custom_allocators);
        extend_unique(&mut self.assume_alloc_free, cfg.assume_alloc_free);
        extend_unique(&mut self.open_traits, cfg.open_traits);
        for contract in cfg.contracts {
            if !self
                .contracts
                .iter()
                .any(|own| own.method == contract.method)
            {
                self.contracts.push(contract);
            }
        }
    }
}

/// The options that leave diagnostics out of the report and the gates, or that the gates deny
/// besides the heap: flags of `check`, and options of `heapguard.toml` for every command.
#[derive(Args, Debug, Clone, Copy, Default)]
pub(crate) struct FilterArgs {
    /// Exclude `heap_unknown_effect` diagnostics from reports and `--deny-alloc` gates.
    #[arg(long)]
    pub(crate) no_unknown: bool,

    /// Leave out cold effects: those that run only on the way to a panic or an `Err` return
    /// (`return Err(..)`, `?`, `map_err`/`ok_or_else` closures), or in a `#[cold]` function or a
    /// `cold_path()` branch of the workspace. They drop out of the report, `--deny-alloc` and the
    /// allocation-free assertions.
    #[arg(long)]
    pub(crate) ignore_cold: bool,

    /// Fail an allocation-free assertion (`--assert-alloc-free`, its prefix form and the
    /// in-source markers) also on a function that may allocate from a foreign allocator, such as
    /// Python's (the `FOREIGN_ALLOC` effect), which the assertion does not count otherwise.
    #[arg(long)]
    pub(crate) deny_foreign_alloc: bool,
}

impl FilterArgs {
    /// Merges the filter options of `heapguard.toml`.
    pub(crate) const fn merge_file_config(&mut self, cfg: &HeapGuardFileConfig) {
        self.no_unknown |= cfg.no_unknown;
        self.ignore_cold |= cfg.ignore_cold;
        self.deny_foreign_alloc |= cfg.deny_foreign_alloc;
    }

    /// The filter that the lint and the gates apply.
    pub(crate) const fn diagnostic_filter(self) -> DiagnosticFilter {
        DiagnosticFilter {
            ignore_cold: self.ignore_cold,
            no_unknown: self.no_unknown,
            deny_foreign_alloc: self.deny_foreign_alloc,
        }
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

    #[command(flatten)]
    pub(crate) filter: FilterArgs,
}

impl CheckArgs {
    /// Merges the options of `heapguard.toml`; the command line takes precedence, and the lists
    /// add up.
    pub(crate) fn merge_file_config(&mut self, mut cfg: HeapGuardFileConfig) {
        self.filter.merge_file_config(&cfg);
        self.deny_alloc |= cfg.deny_alloc;
        extend_unique(
            &mut self.assert_alloc_free,
            mem::take(&mut cfg.assert_alloc_free),
        );
        extend_unique(
            &mut self.assert_alloc_free_prefix,
            mem::take(&mut cfg.assert_alloc_free_prefix),
        );
        self.common.merge_file_config(cfg);
    }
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

    /// Output format (`terminal` or `json`).
    #[arg(long, value_enum, default_value_t = HotspotsFormat::Terminal)]
    pub(crate) format: HotspotsFormat,

    /// Write the hotspots to a file instead of stdout.
    #[arg(short = 'o', long)]
    pub(crate) output: Option<PathBuf>,

    #[command(flatten)]
    pub(crate) common: CommonArgs,
}

#[derive(Args, Debug)]
pub(crate) struct DoctorArgs {
    /// Print the report as JSON.
    #[arg(long)]
    pub(crate) json: bool,

    /// Also check that the standard library of this target is installed for the toolchain.
    #[arg(long, value_name = "TRIPLE")]
    pub(crate) target: Option<String>,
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
