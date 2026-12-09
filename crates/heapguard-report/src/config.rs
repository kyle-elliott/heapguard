//! Shared run configuration, filtering options, and CLI ↔ lint IPC protocol.

use crate::diagnostic::LintCategory;
use crate::json::{self, JsonFileError};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Current JSON schema version for reports, caches, and workspace CHA indices.
pub const SCHEMA_VERSION: u32 = 1;
/// Default maximum interprocedural call depth shared across CLI, lint, and extractor.
pub const DEFAULT_MAX_CALL_DEPTH: usize = 32;
/// Default maximum function-pointer targets per indirect site.
pub const DEFAULT_MAX_FN_TARGETS: usize = 64;
/// Environment variable pointing the lint pass to a serialized [`LintRunConfig`] JSON file.
pub const CONFIG_PATH_ENV: &str = "HEAPGUARD_CONFIG_PATH";

const ENV_MAX_DEPTH: &str = "HEAPGUARD_MAX_DEPTH";
const ENV_MAX_FN_TARGETS: &str = "HEAPGUARD_MAX_FN_TARGETS";
const ENV_INCLUDE_UNWIND: &str = "HEAPGUARD_INCLUDE_UNWIND";
const ENV_INCLUDE_DERIVES: &str = "HEAPGUARD_INCLUDE_DERIVES";
const ENV_IGNORE_COLD: &str = "HEAPGUARD_IGNORE_COLD";
const ENV_NO_UNKNOWN: &str = "HEAPGUARD_NO_UNKNOWN";
const ENV_QUIET: &str = "HEAPGUARD_QUIET";
const ENV_CUSTOM_ALLOCATORS: &str = "HEAPGUARD_CUSTOM_ALLOCATORS";
const ENV_ASSUME_ALLOC_FREE: &str = "HEAPGUARD_ASSUME_ALLOC_FREE";
const ENV_REPORT_DIR: &str = "HEAPGUARD_REPORT_DIR";
const ENV_REPORT_PATH: &str = "HEAPGUARD_REPORT_PATH";
const ENV_CACHE_DIR: &str = "HEAPGUARD_CACHE_DIR";
const ENV_CACHE_OUT: &str = "HEAPGUARD_CACHE_OUT";
const ENV_CHA_INDEX: &str = "HEAPGUARD_CHA_INDEX";

/// Legacy environment variable names recognized by the lint pass when invoked directly via Dylint
/// (cleared by `cargo heapguard` so ambient variables cannot leak into a CLI run).
pub const LEGACY_ENV_VARS: &[&str] = &[
    ENV_MAX_DEPTH,
    ENV_MAX_FN_TARGETS,
    ENV_INCLUDE_UNWIND,
    ENV_INCLUDE_DERIVES,
    ENV_IGNORE_COLD,
    ENV_NO_UNKNOWN,
    ENV_QUIET,
    ENV_CUSTOM_ALLOCATORS,
    ENV_ASSUME_ALLOC_FREE,
    ENV_REPORT_DIR,
    ENV_REPORT_PATH,
    ENV_CACHE_DIR,
    ENV_CACHE_OUT,
    ENV_CHA_INDEX,
];

/// Filter controlling which diagnostics and cold effects are excluded from output and gates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagnosticFilter {
    /// Exclude cold-path effects (panic/`Err`-only paths and `#[cold]` functions).
    pub ignore_cold: bool,
    /// Exclude `heap_unknown_effect` diagnostics.
    pub no_unknown: bool,
}

impl DiagnosticFilter {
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
    /// The deepest call chain that the walk enters.
    pub max_call_depth: usize,
    /// The number of functions that one value may point to.
    pub max_fn_targets: usize,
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
    /// Suppress rustc terminal diagnostics (used for `--format json|sarif` or Pass 1 of CHA).
    pub quiet: bool,
    /// The user's allocator functions.
    pub custom_allocators: Vec<String>,
    /// The rules of `--assume-alloc-free`.
    pub assume_alloc_free: Vec<String>,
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
}

impl Default for LintRunConfig {
    fn default() -> Self {
        Self {
            max_call_depth: DEFAULT_MAX_CALL_DEPTH,
            max_fn_targets: DEFAULT_MAX_FN_TARGETS,
            include_unwind_paths: false,
            include_drops: true,
            skip_derive_macros: true,
            ignore_cold: false,
            no_unknown: false,
            quiet: false,
            custom_allocators: Vec::new(),
            assume_alloc_free: Vec::new(),
            report_path: None,
            report_dir: None,
            cache_out_path: None,
            cache_dir: None,
            summary_cache_paths: Vec::new(),
            cha_index_path: None,
        }
    }
}

impl LintRunConfig {
    /// The diagnostic filter corresponding to `ignore_cold` and `no_unknown`.
    #[must_use]
    pub const fn filter(&self) -> DiagnosticFilter {
        DiagnosticFilter {
            ignore_cold: self.ignore_cold,
            no_unknown: self.no_unknown,
        }
    }

    /// Reads the JSON configuration file at `path`.
    ///
    /// # Errors
    ///
    /// When the file cannot be read or parsed.
    pub fn load_json(path: &Path) -> Result<Self, JsonFileError> {
        json::load(path)
    }

    /// Writes the configuration as JSON to `path`, creating its parent directory.
    ///
    /// # Errors
    ///
    /// When the directory or file cannot be written.
    pub fn save_json(&self, path: &Path) -> Result<(), JsonFileError> {
        json::save(self, path)
    }

    /// Overlays `HEAPGUARD_CONFIG_PATH` (if set) and legacy `HEAPGUARD_*` environment variables
    /// onto `self`.
    pub fn overlay_env(&mut self) {
        if let Some(cfg_path) = std::env::var_os(CONFIG_PATH_ENV)
            && let Ok(loaded) = Self::load_json(Path::new(&cfg_path))
        {
            *self = loaded;
        }
        if let Ok(v) = std::env::var(ENV_MAX_DEPTH)
            && let Ok(n) = v.parse::<usize>()
        {
            self.max_call_depth = n;
        }
        if let Ok(v) = std::env::var(ENV_MAX_FN_TARGETS)
            && let Ok(n) = v.parse::<usize>()
        {
            self.max_fn_targets = n;
        }
        if std::env::var_os(ENV_INCLUDE_UNWIND).is_some_and(|v| v == "1") {
            self.include_unwind_paths = true;
        }
        if std::env::var_os(ENV_INCLUDE_DERIVES).is_some_and(|v| v == "1") {
            self.skip_derive_macros = false;
        }
        if std::env::var_os(ENV_IGNORE_COLD).is_some_and(|v| v == "1") {
            self.ignore_cold = true;
        }
        if std::env::var_os(ENV_NO_UNKNOWN).is_some_and(|v| v == "1") {
            self.no_unknown = true;
        }
        if std::env::var_os(ENV_QUIET).is_some_and(|v| v == "1") {
            self.quiet = true;
        }
        if let Ok(v) = std::env::var(ENV_CUSTOM_ALLOCATORS) {
            for item in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                self.custom_allocators.push(item.to_owned());
            }
        }
        if let Ok(v) = std::env::var(ENV_ASSUME_ALLOC_FREE) {
            for item in v.lines().map(str::trim).filter(|s| !s.is_empty()) {
                self.assume_alloc_free.push(item.to_owned());
            }
        }
        if let Some(dir) = std::env::var_os(ENV_REPORT_DIR) {
            self.report_dir = Some(PathBuf::from(dir));
        }
        if self.report_path.is_none()
            && let Some(path) = std::env::var_os(ENV_REPORT_PATH)
        {
            self.report_path = Some(PathBuf::from(path));
        }
        if let Some(dir) = std::env::var_os(ENV_CACHE_DIR) {
            self.cache_dir = Some(PathBuf::from(dir));
        }
        if self.cache_out_path.is_none()
            && let Some(path) = std::env::var_os(ENV_CACHE_OUT)
        {
            self.cache_out_path = Some(PathBuf::from(path));
        }
        if let Some(path) = std::env::var_os(ENV_CHA_INDEX) {
            self.cha_index_path = Some(PathBuf::from(path));
        }
    }
}

/// Canonical filename for a per-crate JSON report inside a report directory.
#[must_use]
pub fn report_file_name(crate_name: &str, is_bin: bool) -> String {
    if is_bin {
        format!("{crate_name}.bin.report.json")
    } else {
        format!("{crate_name}.report.json")
    }
}

/// Canonical filename for a per-crate JSON summary cache inside a cache directory.
#[must_use]
pub fn cache_file_name(crate_name: &str, is_bin: bool) -> String {
    if is_bin {
        format!("{crate_name}.bin.cache.json")
    } else {
        format!("{crate_name}.cache.json")
    }
}
