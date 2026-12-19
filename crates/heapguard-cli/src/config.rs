//! The options of `heapguard.toml`.

use crate::AnalysisMode;
use anyhow::{Context, Result};
use heapguard_analysis::{Contract, ContractEffect};
use serde::{Deserialize, Deserializer};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Optional persistent workspace/crate configuration loaded from `heapguard.toml`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each bool is an independent option of `heapguard.toml`"
)]
pub struct HeapGuardFileConfig {
    /// The analysis mode (`--mode`): `"fast"`, `"cached"`, or `"deep"`.
    pub mode: Option<AnalysisMode>,
    /// Enable workspace `--closed-world` CHA by default.
    pub closed_world: bool,
    /// Include `#[derive(...)]` implementations in diagnostics.
    pub include_derives: bool,
    /// Include panic/unwind cleanup paths.
    pub include_unwind: bool,
    /// The most times that one function may recur on a call chain with larger generic arguments
    /// (a polymorphic recursion).
    pub max_recursion: Option<usize>,
    /// The number of functions that one value may point to: a call through a function pointer
    /// that may reach more stays unknown.
    pub max_fn_targets: Option<usize>,
    /// The most conditions of one generic function (the calls through its type parameters that
    /// each instance resolves): a function with more is unknown.
    pub max_conditions: Option<usize>,
    /// The most specializations of one function for the function pointers and `dyn` types that
    /// its callers pass: a call past it walks the function without them.
    pub max_specializations: Option<usize>,
    /// Default Cargo features to activate.
    pub features: Vec<String>,
    /// Activate all Cargo features by default.
    pub all_features: bool,
    /// Disable default Cargo features.
    pub no_default_features: bool,
    /// The Cargo profile to analyze (`--profile`, with its default when unset).
    pub profile: Option<String>,
    /// The target to analyze (`--target`): the host when unset.
    pub target: Option<String>,
    /// Additional custom allocator function paths (Layer 1 terminals).
    pub custom_allocators: Vec<String>,
    /// Callees trusted as allocation-free (`--assume-alloc-free`): functions, instances and call
    /// sites.
    pub assume_alloc_free: Vec<String>,
    /// Traits to keep open under `--closed-world`, matched as `--open-trait` matches them.
    pub open_traits: Vec<String>,
    /// The trait contracts (`--contract`): the table `[contracts]`, which gives each trait method
    /// or trait its effect (`"log::Log::log" = "alloc-free"`), in the order of the keys.
    #[serde(deserialize_with = "contracts_table")]
    pub contracts: Vec<Contract>,
    /// Function paths enforced as allocation-free on every `check` (`--assert-alloc-free`).
    pub assert_alloc_free: Vec<String>,
    /// Path prefixes whose functions are enforced as allocation-free
    /// (`--assert-alloc-free-prefix`).
    pub assert_alloc_free_prefix: Vec<String>,
    /// Fail `check` if any allocation diagnostic is emitted.
    pub deny_alloc: bool,
    /// Fail an allocation-free assertion on an allocation of a foreign allocator
    /// (`--deny-foreign-alloc`).
    pub deny_foreign_alloc: bool,
    /// Exclude `heap_unknown_effect` diagnostics from reports and `--deny-alloc` gates.
    pub no_unknown: bool,
    /// Leave cold effects out of reports and gates (`--ignore-cold`).
    pub ignore_cold: bool,
}

/// The contracts of the table `[contracts]`, each a trait method and its effect.
fn contracts_table<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Contract>, D::Error> {
    BTreeMap::<String, ContractEffect>::deserialize(deserializer)?
        .into_iter()
        .map(|(method, effect)| Contract::new(&method, effect).map_err(serde::de::Error::custom))
        .collect()
}

impl HeapGuardFileConfig {
    /// Load configuration from an explicit `--config` path, or auto-discover `heapguard.toml`
    /// in the manifest directory / workspace root.
    pub fn load(explicit: Option<&Path>, manifest_path: Option<&Path>) -> Result<Option<Self>> {
        let path = if let Some(p) = explicit {
            p.to_path_buf()
        } else {
            let start_dir: PathBuf = match manifest_path {
                Some(mp) => mp
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
                None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            };
            let candidate = start_dir.join("heapguard.toml");
            if !candidate.is_file() {
                return Ok(None);
            }
            candidate
        };

        let content = fs::read_to_string(&path)
            .with_context(|| format!("failed to read config file `{}`", path.display()))?;
        let cfg: Self = toml::from_str(&content)
            .with_context(|| format!("failed to parse TOML config `{}`", path.display()))?;
        Ok(Some(cfg))
    }
}
