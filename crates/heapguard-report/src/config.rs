//! Shared run configuration, filtering options, and CLI ↔ lint IPC protocol.

use crate::crate_id::{CrateId, TargetKind};
use crate::diagnostic::LintCategory;
use crate::json;
use heapguard_analysis::Contract;
use heapguard_models::ExtendedEffects;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Current JSON schema version for reports, caches, and workspace CHA indices: 3 since generic
/// functions have conditions (HeapGuard 0.3); 2 since the keys are canonical paths (HeapGuard
/// 0.2).
pub const SCHEMA_VERSION: u32 = 3;
/// Default of the recursion limit of the walk ([`LintRunConfig::max_recursion`]), shared across
/// CLI, lint, and extractor: the most times that one function recurs on a call chain with larger
/// generic arguments than each time before. Only a polymorphic recursion (`f::<T>` calling
/// `f::<Vec<T>>`) reaches it, which `cargo check` compiles and a build would reject. 32 is ten
/// times the most that a finite chain of the measured crates (`serde_json`, `tokio`, `rayon`,
/// `axum`, `cargo_metadata` and others) recurs: 3 times.
pub const DEFAULT_MAX_RECURSION: usize = 32;
/// Default maximum function-pointer targets per indirect site.
pub const DEFAULT_MAX_FN_TARGETS: usize = 64;
/// Default of the specializations of one function ([`LintRunConfig::max_specializations`]): the
/// most 1-CFA specializations of a function for the function pointers and `dyn` types that its
/// callers pass. A call past it walks the function without them, so a pointer of an argument
/// stays unknown. Specializations with the same values share one. Measured on 24 crates of the
/// 500 most downloaded in `--mode deep`: `syn` calls the private `peek_impl` with the `peek` and
/// `display` of more than 32 token types, which 32 left unknown (258 functions with an
/// `unresolved function pointer` in `syn`, 8 with 64); 64 resolves every specialization that 256
/// does, for 0.18% more instructions (1.1% in `rayon`), and 256 costs 4.5% more in `rayon`.
pub const DEFAULT_MAX_SPECIALIZATIONS: usize = 64;
/// Environment variable pointing the lint pass to a serialized [`LintRunConfig`] JSON file.
pub const CONFIG_PATH_ENV: &str = "HEAPGUARD_CONFIG_PATH";
/// Environment variable that turns the lint pass into the self-check of `cargo heapguard doctor`:
/// the file that receives its [`SelfCheckReport`](crate::SelfCheckReport) in place of an analysis.
pub const SELF_CHECK_ENV: &str = "HEAPGUARD_SELF_CHECK";
/// Environment variable that holds the options that the summaries of the dependencies depend on
/// ([`LintRunConfig::summary_options`]). The lint records its value in the dep-info of each
/// crate, so Cargo checks a dependency again, and the lint summarizes it again, when they change.
pub const SUMMARY_OPTIONS_ENV: &str = "HEAPGUARD_SUMMARY_OPTIONS";
/// The variable in which Cargo gives each compilation the directory of the manifest of its
/// package.
const MANIFEST_DIR_ENV: &str = "CARGO_MANIFEST_DIR";

/// A legacy `HEAPGUARD_*` variable of a direct Dylint run, and how [`LintRunConfig::overlay_env`]
/// applies its value.
struct EnvVar {
    name: &'static str,
    apply: fn(&mut LintRunConfig, OsString),
}

/// The legacy variables that [`LintRunConfig::overlay_env`] reads, in the order that it applies
/// them. A number or a path replaces the configured one, except that `HEAPGUARD_REPORT_PATH` and
/// `HEAPGUARD_CACHE_OUT` only fill a file that the configuration leaves unset; a flag is on for
/// `1`; a list adds to the configured one.
const ENV_VARS: [EnvVar; 16] = [
    EnvVar {
        name: "HEAPGUARD_MAX_RECURSION",
        apply: |config, value| {
            if let Some(n) = parse_count(&value) {
                config.max_recursion = n;
            }
        },
    },
    EnvVar {
        name: "HEAPGUARD_MAX_FN_TARGETS",
        apply: |config, value| {
            if let Some(n) = parse_count(&value) {
                config.max_fn_targets = n;
            }
        },
    },
    EnvVar {
        name: "HEAPGUARD_MAX_CONDITIONS",
        apply: |config, value| {
            if let Some(n) = parse_count(&value) {
                config.max_conditions = n;
            }
        },
    },
    EnvVar {
        name: "HEAPGUARD_MAX_SPECIALIZATIONS",
        apply: |config, value| {
            if let Some(n) = parse_count(&value) {
                config.max_specializations = n;
            }
        },
    },
    EnvVar {
        name: "HEAPGUARD_INCLUDE_UNWIND",
        apply: |config, value| config.include_unwind_paths |= is_on(&value),
    },
    EnvVar {
        name: "HEAPGUARD_INCLUDE_DERIVES",
        apply: |config, value| config.skip_derive_macros &= !is_on(&value),
    },
    EnvVar {
        name: "HEAPGUARD_IGNORE_COLD",
        apply: |config, value| config.ignore_cold |= is_on(&value),
    },
    EnvVar {
        name: "HEAPGUARD_NO_UNKNOWN",
        apply: |config, value| config.no_unknown |= is_on(&value),
    },
    EnvVar {
        name: "HEAPGUARD_QUIET",
        apply: |config, value| config.quiet |= is_on(&value),
    },
    EnvVar {
        name: "HEAPGUARD_CUSTOM_ALLOCATORS",
        apply: |config, value| {
            if let Some(list) = value.to_str() {
                config.custom_allocators.extend(list_items(list.split(',')));
            }
        },
    },
    EnvVar {
        name: "HEAPGUARD_ASSUME_ALLOC_FREE",
        apply: |config, value| {
            if let Some(list) = value.to_str() {
                config.assume_alloc_free.extend(list_items(list.lines()));
            }
        },
    },
    EnvVar {
        name: "HEAPGUARD_REPORT_DIR",
        apply: |config, value| config.report_dir = Some(value.into()),
    },
    EnvVar {
        name: "HEAPGUARD_REPORT_PATH",
        apply: |config, value| {
            config.report_path.get_or_insert_with(|| value.into());
        },
    },
    EnvVar {
        name: "HEAPGUARD_CACHE_DIR",
        apply: |config, value| config.cache_dir = Some(value.into()),
    },
    EnvVar {
        name: "HEAPGUARD_CACHE_OUT",
        apply: |config, value| {
            config.cache_out_path.get_or_insert_with(|| value.into());
        },
    },
    EnvVar {
        name: "HEAPGUARD_CHA_INDEX",
        apply: |config, value| config.cha_index_path = Some(value.into()),
    },
];

/// The value of a count variable, when it is one.
fn parse_count(value: &OsStr) -> Option<usize> {
    value.to_str()?.parse().ok()
}

/// True if a flag variable turns its flag on.
fn is_on(value: &OsStr) -> bool {
    value == "1"
}

/// The non-empty trimmed items of a list variable.
fn list_items<'a>(items: impl Iterator<Item = &'a str>) -> impl Iterator<Item = String> {
    items
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
}

/// The names of [`ENV_VARS`].
const ENV_VAR_NAMES: [&str; ENV_VARS.len()] = {
    let mut names = [""; ENV_VARS.len()];
    let mut i = 0;
    while i < names.len() {
        names[i] = ENV_VARS[i].name;
        i += 1;
    }
    names
};

/// The legacy `HEAPGUARD_*` variables that the lint pass reads when Dylint runs it directly
/// ([`LintRunConfig::overlay_env`]); `cargo heapguard` clears them so ambient variables cannot
/// leak into a CLI run.
pub const LEGACY_ENV_VARS: &[&str] = &ENV_VAR_NAMES;

/// Filter controlling which diagnostics and cold effects are excluded from output and gates, and
/// what else the allocation-free assertions deny.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagnosticFilter {
    /// Exclude cold-path effects (panic/`Err`-only paths and `#[cold]` functions).
    pub ignore_cold: bool,
    /// Exclude `heap_unknown_effect` diagnostics.
    pub no_unknown: bool,
    /// An allocation-free assertion also fails on an allocation of a foreign allocator
    /// (`--deny-foreign-alloc`).
    pub deny_foreign_alloc: bool,
}

impl DiagnosticFilter {
    /// Returns true if an allocation-free assertion fails on the extended effects `extended` of a
    /// function that is allocation-free: an allocation of a foreign allocator under
    /// `deny_foreign_alloc`.
    #[must_use]
    pub const fn denies(self, extended: ExtendedEffects) -> bool {
        self.deny_foreign_alloc && extended.contains(ExtendedEffects::FOREIGN_ALLOC)
    }

    /// Returns true if a diagnostic with `category` and `cold` should be kept.
    #[must_use]
    pub const fn allows(self, category: LintCategory, cold: bool) -> bool {
        !((self.no_unknown && category.is_unknown()) || (self.ignore_cold && cold))
    }
}

/// Shared configuration passed from `cargo heapguard` to `heapguard_lint` (and also loadable from
/// `[heapguard_lint]` in `dylint.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each bool is an independent analysis or output flag shared between CLI and lint"
)]
pub struct LintRunConfig {
    /// The recursion limit of the walk: the most times that one function may recur on a call
    /// chain with larger generic arguments than each time before (a polymorphic recursion). A
    /// call past it stays unknown; any other call chain is walked to its end.
    pub max_recursion: usize,
    /// The number of functions that one value may point to.
    pub max_fn_targets: usize,
    /// The most conditions of one generic function (the calls through its type parameters that
    /// each instance resolves): a function with more is unknown.
    pub max_conditions: usize,
    /// The most 1-CFA specializations of one function for the function pointers and `dyn` types
    /// that its callers pass: a call past it walks the function without them.
    pub max_specializations: usize,
    /// Count the calls that run only while unwinding.
    pub include_unwind_paths: bool,
    /// Count heap-owning drop glue.
    pub include_drops: bool,
    /// Leave out the functions of `#[derive(..)]`.
    pub skip_derive_macros: bool,
    /// Suppress cold-path diagnostics and evaluate `alloc_free` on hot effects only.
    pub ignore_cold: bool,
    /// Suppress `heap_unknown_effect` diagnostics.
    pub no_unknown: bool,
    /// An in-source allocation-free marker also fails on an allocation of a foreign allocator
    /// (`--deny-foreign-alloc`).
    pub deny_foreign_alloc: bool,
    /// Emit no rustc diagnostics (`--format json|sarif` and the commands that print none).
    pub quiet: bool,
    /// The user's allocator functions.
    pub custom_allocators: Vec<String>,
    /// The rules of `--assume-alloc-free`.
    pub assume_alloc_free: Vec<String>,
    /// The trait contracts (`[contracts]` of `heapguard.toml`, `--contract`): of two that name
    /// one trait method, or two that name its trait, the first applies.
    pub contracts: Vec<Contract>,
    /// Explicit JSON report output file.
    pub report_path: Option<PathBuf>,
    /// Directory receiving per-crate JSON reports.
    pub report_dir: Option<PathBuf>,
    /// Explicit summary cache output file.
    pub cache_out_path: Option<PathBuf>,
    /// Directory holding per-crate summary caches.
    pub cache_dir: Option<PathBuf>,
    /// Explicit external summary cache files to load.
    pub summary_cache_paths: Vec<PathBuf>,
    /// Workspace CHA index path for `--closed-world`.
    pub cha_index_path: Option<PathBuf>,
    /// The kind of each example and bench of the workspace members, by the canonical path of the
    /// root file of its crate. Cargo compiles an example as it compiles a binary, and a bench as
    /// an integration test, so only the targets of the manifest tell them apart.
    pub target_kinds: FxHashMap<PathBuf, TargetKind>,
    /// The manifest directories of the workspace members when the run summarizes the
    /// dependencies (`--mode cached`): the driver compiles every crate, and a crate of another
    /// package is a dependency that writes its summaries beside its build artifacts and nothing
    /// else ([`Self::is_dependency`]). Empty when the lint runs on the workspace members only.
    pub workspace_members: Vec<PathBuf>,
}

impl Default for LintRunConfig {
    fn default() -> Self {
        Self {
            max_recursion: DEFAULT_MAX_RECURSION,
            max_fn_targets: DEFAULT_MAX_FN_TARGETS,
            max_conditions: heapguard_analysis::DEFAULT_MAX_CONDITIONS,
            max_specializations: DEFAULT_MAX_SPECIALIZATIONS,
            include_unwind_paths: false,
            include_drops: true,
            skip_derive_macros: true,
            ignore_cold: false,
            no_unknown: false,
            deny_foreign_alloc: false,
            quiet: false,
            custom_allocators: Vec::new(),
            assume_alloc_free: Vec::new(),
            contracts: Vec::new(),
            report_path: None,
            report_dir: None,
            cache_out_path: None,
            cache_dir: None,
            summary_cache_paths: Vec::new(),
            cha_index_path: None,
            target_kinds: FxHashMap::default(),
            workspace_members: Vec::new(),
        }
    }
}

impl LintRunConfig {
    /// The file of the JSON report of the crate `id`: `report_path`, else its file in
    /// `report_dir`; none when the run writes no report.
    #[must_use]
    pub fn report_destination(&self, id: CrateId<'_>) -> Option<PathBuf> {
        destination(
            self.report_path.as_deref(),
            self.report_dir.as_deref(),
            || id.report_file_name(),
        )
    }

    /// The file of the summary cache of the crate `id` with the stable crate id
    /// `stable_crate_id`: `cache_out_path`, else its file in `cache_dir`; none when the run writes
    /// none.
    #[must_use]
    pub fn cache_destination(&self, id: CrateId<'_>, stable_crate_id: u64) -> Option<PathBuf> {
        destination(
            self.cache_out_path.as_deref(),
            self.cache_dir.as_deref(),
            || id.cache_file_name(stable_crate_id),
        )
    }

    /// True if the crate under compilation is a dependency of the workspace: the run summarizes
    /// the dependencies, and Cargo compiles the crate for a package that is no member.
    #[must_use]
    pub fn is_dependency(&self) -> bool {
        !self.workspace_members.is_empty()
            && std::env::var_os(MANIFEST_DIR_ENV)
                .is_some_and(|dir| !self.workspace_members.iter().any(|member| *member == dir))
    }

    /// The options that a summary depends on besides the code, as the text of
    /// [`SUMMARY_OPTIONS_ENV`]: the recursion, target, condition and specialization limits, the
    /// unwind and drop paths, and the rules and the contracts of the user.
    #[must_use]
    pub fn summary_options(&self) -> String {
        serde_json::json!({
            "max_recursion": self.max_recursion,
            "max_fn_targets": self.max_fn_targets,
            "max_conditions": self.max_conditions,
            "max_specializations": self.max_specializations,
            "include_unwind_paths": self.include_unwind_paths,
            "include_drops": self.include_drops,
            "custom_allocators": self.custom_allocators,
            "assume_alloc_free": self.assume_alloc_free,
            "contracts": self.contracts,
        })
        .to_string()
    }

    /// The diagnostic filter corresponding to `ignore_cold`, `no_unknown` and
    /// `deny_foreign_alloc`.
    #[must_use]
    pub const fn filter(&self) -> DiagnosticFilter {
        DiagnosticFilter {
            ignore_cold: self.ignore_cold,
            no_unknown: self.no_unknown,
            deny_foreign_alloc: self.deny_foreign_alloc,
        }
    }

    /// The configuration that `cargo heapguard` wrote for the run (`HEAPGUARD_CONFIG_PATH`), if
    /// any: it replaces that of `dylint.toml`, which a crate outside the workspace cannot find.
    #[must_use]
    pub fn of_run() -> Option<Self> {
        Self::load_json(Path::new(&std::env::var_os(CONFIG_PATH_ENV)?)).ok()
    }

    /// Overlays the [`LEGACY_ENV_VARS`] onto `self`.
    pub fn overlay_env(&mut self) {
        for var in &ENV_VARS {
            if let Some(value) = std::env::var_os(var.name) {
                (var.apply)(self, value);
            }
        }
    }
}

json::json_file_methods!(LintRunConfig);

/// The `explicit` file, else the file `file_name` in `dir`.
fn destination(
    explicit: Option<&Path>,
    dir: Option<&Path>,
    file_name: impl FnOnce() -> String,
) -> Option<PathBuf> {
    explicit
        .map(Path::to_path_buf)
        .or_else(|| dir.map(|dir| dir.join(file_name())))
}
