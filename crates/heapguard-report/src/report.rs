use crate::diagnostic::{LintCategory, ProjectedDiagnostic, project_site};
use heapguard_analysis::{AnalysisResult, CallGraph, SourceSpan};
use heapguard_models::{EffectSummary, ExtendedEffects};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// Structured expression-level diagnostic entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExprReportEntry {
    pub function: String,
    pub span: SourceSpan,
    pub category: LintCategory,
    pub headline: String,
    pub witness: Vec<String>,
    pub witness_tree: String,
    pub condition: Option<String>,
    pub size: Option<String>,
    pub call_edges: usize,
}

/// Structured per-function effect summary entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionReportEntry {
    pub key: String,
    pub display_name: String,
    pub is_local: bool,
    pub effects: EffectSummary,
    #[serde(default)]
    pub extended_effects: ExtendedEffects,
    pub allocation_free: bool,
    #[serde(default)]
    pub asserted_alloc_free: bool,
    pub primary_witness: Option<Vec<String>>,
}

/// Complete structured crate analysis report serialized as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrateReport {
    pub schema_version: u32,
    pub crate_name: String,
    pub functions: Vec<FunctionReportEntry>,
    pub diagnostics: Vec<ExprReportEntry>,
}

impl CrateReport {
    #[must_use]
    pub fn build(crate_name: impl Into<String>, graph: &CallGraph, result: &AnalysisResult) -> Self {
        Self::build_filtered(crate_name, graph, result, &rustc_hash::FxHashSet::default())
    }

    #[must_use]
    pub fn build_filtered(
        crate_name: impl Into<String>,
        graph: &CallGraph,
        result: &AnalysisResult,
        skip_nodes: &rustc_hash::FxHashSet<heapguard_analysis::NodeId>,
    ) -> Self {
        Self::build_with_options(
            crate_name,
            graph,
            result,
            skip_nodes,
            &rustc_hash::FxHashSet::default(),
        )
    }

    #[must_use]
    pub fn build_with_options(
        crate_name: impl Into<String>,
        graph: &CallGraph,
        result: &AnalysisResult,
        skip_nodes: &rustc_hash::FxHashSet<heapguard_analysis::NodeId>,
        asserted_alloc_free_nodes: &rustc_hash::FxHashSet<heapguard_analysis::NodeId>,
    ) -> Self {
        let mut functions = Vec::new();
        for node in graph.nodes() {
            if !node.is_local || skip_nodes.contains(&node.id) {
                continue;
            }
            if let Some(summary) = result.summaries.get(&node.id) {
                let primary_witness = summary.primary_site.as_ref().map(|site| {
                    result
                        .witnesses
                        .get(site.witness)
                        .frames
                        .iter()
                        .map(|f| f.function_name.clone())
                        .collect()
                });
                functions.push(FunctionReportEntry {
                    key: summary.key.clone(),
                    display_name: summary.display_name.clone(),
                    is_local: node.is_local,
                    effects: summary.effects,
                    extended_effects: summary.extended_effects,
                    allocation_free: summary.effects.is_allocation_free(),
                    asserted_alloc_free: asserted_alloc_free_nodes.contains(&node.id),
                    primary_witness,
                });
            }
        }

        let mut diagnostics = Vec::new();
        let mut seen_spans: rustc_hash::FxHashSet<(&str, u32, u32)> =
            rustc_hash::FxHashSet::default();
        for edge in graph.edges() {
            let caller = graph.node(edge.caller);
            if !caller.is_local || skip_nodes.contains(&caller.id) {
                continue;
            }
            if let Some(site) = result.edge_sites.get(&edge.id) {
                if !site.span.is_dummy()
                    && !seen_spans.insert((
                        site.span.file.as_str(),
                        site.span.byte_start,
                        site.span.byte_end,
                    ))
                {
                    continue;
                }
                let proj: ProjectedDiagnostic = project_site(site, &result.witnesses);
                let witness = result
                    .witnesses
                    .get(site.witness)
                    .frames
                    .iter()
                    .map(|f| f.function_name.clone())
                    .collect();
                diagnostics.push(ExprReportEntry {
                    function: caller.display_name.clone(),
                    span: site.span.clone(),
                    category: proj.category,
                    headline: proj.headline,
                    witness,
                    witness_tree: proj.witness_tree,
                    condition: proj.condition_note,
                    size: proj.size_note,
                    call_edges: proj.call_edges,
                });
            }
        }

        Self {
            schema_version: 1,
            crate_name: crate_name.into(),
            functions,
            diagnostics,
        }
    }

    pub fn load_json(path: &Path) -> std::io::Result<Self> {
        let content = fs::read_to_string(path)?;
        serde_json::from_str(&content)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    pub fn write_json(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        fs::write(path, json)
    }
}

/// Aggregated multi-crate workspace analysis report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceReport {
    pub schema_version: u32,
    pub crates: Vec<CrateReport>,
}

impl WorkspaceReport {
    #[must_use]
    pub fn from_crates(crates: Vec<CrateReport>) -> Self {
        Self {
            schema_version: 1,
            crates,
        }
    }

    /// Find all function entries matching a substring or exact name across the workspace.
    #[must_use]
    pub fn find_functions(&self, query: &str) -> Vec<(&str, &FunctionReportEntry)> {
        let mut out = Vec::new();
        for c in &self.crates {
            for f in &c.functions {
                if f.display_name == query || f.key == query || f.display_name.contains(query) {
                    out.push((c.crate_name.as_str(), f));
                }
            }
        }
        out
    }

    pub fn load_json(path: &Path) -> std::io::Result<Self> {
        let content = fs::read_to_string(path)?;
        serde_json::from_str(&content)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    pub fn write_json(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        fs::write(path, json)
    }
}

/// Serializable cross-crate summary cache used by `--mode cached` and `--closed-world`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrateSummaryCache {
    pub schema_version: u32,
    pub crate_name: String,
    pub summaries: FxHashMap<String, CachedFunctionSummary>,
    /// Map from canonical trait-method key (`<trait_crate>::...::Trait::method`)
    /// to concrete trait-impl method summaries defined in this crate.
    #[serde(default)]
    pub trait_impls: BTreeMap<String, Vec<TraitImplSummary>>,
    /// Canonical trait-method keys of unresolved `Virtual` (`dyn Trait`) calls encountered
    /// while analyzing this crate (used by `--closed-world` Pass 2 to skip unaffected crates).
    #[serde(default)]
    pub unresolved_virtual_methods: Vec<String>,
}

/// A single concrete (or blanket) implementation of a trait method exported for workspace CHA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraitImplSummary {
    /// Compiler-canonical cache key of the implementing method (deduplication key).
    pub impl_cache_key: String,
    /// Human-readable display name (e.g. `<PeModule as Module>::load_base`).
    pub impl_display_name: String,
    /// True if this impl is a non-delegating blanket impl (`impl<T: ...> Trait for T`),
    /// which prevents sound closed-world enumeration.
    #[serde(default)]
    pub is_non_delegating_blanket: bool,
    pub summary: CachedFunctionSummary,
}

/// Merged workspace-wide Class Hierarchy Analysis (CHA) index used by `--closed-world`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceChaIndex {
    pub schema_version: u32,
    /// Map from canonical trait-method key to all concrete impls across the workspace.
    pub trait_impls: BTreeMap<String, Vec<TraitImplSummary>>,
    /// Traits explicitly forced open via `--open-trait`.
    #[serde(default)]
    pub open_traits: Vec<String>,
}

impl WorkspaceChaIndex {
    /// Merge `trait_impls` from all crate caches in the workspace into a deduplicated CHA index.
    #[must_use]
    pub fn merge_from_caches(caches: &[CrateSummaryCache], open_traits: Vec<String>) -> Self {
        let mut merged: BTreeMap<&str, BTreeMap<&str, &TraitImplSummary>> = BTreeMap::new();
        for cache in caches {
            for (trait_method_key, entries) in &cache.trait_impls {
                let bucket = merged.entry(trait_method_key.as_str()).or_default();
                for entry in entries {
                    bucket.insert(entry.impl_cache_key.as_str(), entry);
                }
            }
        }
        let trait_impls = merged
            .into_iter()
            .map(|(k, map)| {
                (
                    k.to_owned(),
                    map.into_values().cloned().collect(),
                )
            })
            .collect();
        Self {
            schema_version: 1,
            trait_impls,
            open_traits,
        }
    }

    /// Returns true if a trait must remain open (stdlib traits or user `--open-trait` patterns).
    #[must_use]
    pub fn is_trait_open(&self, trait_method_cache_key: &str, trait_def_path: &str) -> bool {
        if trait_method_cache_key.starts_with("core::")
            || trait_method_cache_key.starts_with("alloc::")
            || trait_method_cache_key.starts_with("std::")
            || trait_def_path.starts_with("core::")
            || trait_def_path.starts_with("alloc::")
            || trait_def_path.starts_with("std::")
        {
            return true;
        }
        self.open_traits.iter().any(|pat| {
            let p = pat.trim();
            !p.is_empty()
                && (trait_method_cache_key.starts_with(p)
                    || trait_method_cache_key.contains(p)
                    || trait_def_path.starts_with(p)
                    || trait_def_path.contains(p))
        })
    }

    /// Look up closed-world candidate impls for a canonical trait-method key.
    /// Returns `None` if the trait is open, has no known impls, or has a non-delegating blanket impl.
    #[must_use]
    pub fn lookup(
        &self,
        trait_method_cache_key: &str,
        trait_def_path: &str,
    ) -> Option<&[TraitImplSummary]> {
        if self.is_trait_open(trait_method_cache_key, trait_def_path) {
            return None;
        }
        let entries = self.trait_impls.get(trait_method_cache_key)?;
        if entries.is_empty() || entries.iter().any(|e| e.is_non_delegating_blanket) {
            return None;
        }
        Some(entries.as_slice())
    }

    /// Effect-only fingerprint used to detect fixed-point convergence across Pass 2 iterations.
    #[must_use]
    pub fn effect_fingerprint(
        &self,
    ) -> BTreeMap<String, Vec<(String, EffectSummary, ExtendedEffects)>> {
        self.trait_impls
            .iter()
            .map(|(k, entries)| {
                let sig = entries
                    .iter()
                    .map(|e| {
                        (
                            e.impl_cache_key.clone(),
                            e.summary.effects,
                            e.summary.extended_effects,
                        )
                    })
                    .collect();
                (k.clone(), sig)
            })
            .collect()
    }

    pub fn load_json(path: &Path) -> std::io::Result<Self> {
        let content = fs::read_to_string(path)?;
        serde_json::from_str(&content)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    pub fn save_json(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        fs::write(path, json)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedFunctionSummary {
    pub display_name: String,
    #[serde(default)]
    pub def_path: String,
    pub effects: EffectSummary,
    #[serde(default)]
    pub extended_effects: ExtendedEffects,
    pub witness_frames: Vec<String>,
    pub call_edges: usize,
}

impl CrateSummaryCache {
    #[must_use]
    pub fn from_analysis(
        crate_name: impl Into<String>,
        graph: &CallGraph,
        result: &AnalysisResult,
    ) -> Self {
        let crate_name = crate_name.into();
        let mut summaries = FxHashMap::default();
        for node in graph.nodes() {
            if !node.is_local {
                continue;
            }
            if let Some(sum) = result.summaries.get(&node.id) {
                let (witness_frames, call_edges) = match &sum.primary_site {
                    Some(site) => {
                        let w = result.witnesses.get(site.witness);
                        (
                            w.frames.iter().map(|f| f.function_name.clone()).collect(),
                            site.call_edges,
                        )
                    }
                    None => (Vec::new(), 0),
                };
                let entry = CachedFunctionSummary {
                    display_name: sum.display_name.clone(),
                    def_path: node.def_path.clone(),
                    effects: sum.effects,
                    extended_effects: sum.extended_effects,
                    witness_frames,
                    call_edges,
                };
                // Store under canonical DefPath cache_key (invariant across `pub use` re-exports),
                // local key, and crate-qualified key for reliable cross-crate resolution!
                let already_qualified = sum
                    .key
                    .strip_prefix(crate_name.as_str())
                    .is_some_and(|rest| rest.starts_with("::"));
                let need_cache_key = !node.cache_key.is_empty() && node.cache_key != sum.key;
                if need_cache_key {
                    summaries.insert(node.cache_key.clone(), entry.clone());
                }
                if !already_qualified {
                    summaries.insert(sum.key.clone(), entry.clone());
                    let mut qualified = String::with_capacity(crate_name.len() + 2 + sum.key.len());
                    qualified.push_str(&crate_name);
                    qualified.push_str("::");
                    qualified.push_str(&sum.key);
                    summaries.insert(qualified, entry);
                } else {
                    summaries.insert(sum.key.clone(), entry);
                }
            }
        }
        Self {
            schema_version: 1,
            crate_name,
            summaries,
            trait_impls: BTreeMap::new(),
            unresolved_virtual_methods: Vec::new(),
        }
    }

    pub fn load_json(path: &Path) -> std::io::Result<Self> {
        let content = fs::read_to_string(path)?;
        serde_json::from_str(&content)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    pub fn save_json(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        fs::write(path, json)
    }
}
