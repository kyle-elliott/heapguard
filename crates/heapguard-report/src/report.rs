//! The JSON reports of a crate and a workspace, the summary caches of crates, and the workspace
//! index of trait implementations.

use crate::config::{DiagnosticFilter, SCHEMA_VERSION};
use crate::diagnostic::{LintCategory, ProjectedDiagnostic, project_site};
use crate::json::{self, JsonFileError};
use heapguard_analysis::{
    AllocationSite, AnalysisResult, CallGraph, FunctionNode, FunctionSummary, IncompleteReason,
    NodeId, SourceSpan, UnknownSite, Witness, WitnessFrame, site_priority,
};
use heapguard_models::{AbstractPredicate, EffectSummary, ExtendedEffects};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Structured expression-level diagnostic entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExprReportEntry {
    /// The function that holds the expression.
    pub function: String,
    /// The location of the expression.
    pub span: SourceSpan,
    /// The lint of the diagnostic.
    pub category: LintCategory,
    /// The first line of the diagnostic.
    pub headline: String,
    /// The frames of the witness, from the function to the allocation.
    pub witness: Vec<String>,
    /// The source location (`file:line:col`) of each frame of `witness`: where it calls the next
    /// frame. `None` for frames without one (allocator models, opaque callees).
    #[serde(default)]
    pub witness_locations: Vec<Option<String>>,
    /// The witness as an indented tree.
    pub witness_tree: String,
    /// The condition of the allocation, when it has one.
    pub condition: Option<String>,
    /// The size of the allocation, when it is known.
    pub size: Option<String>,
    /// The call edges between the expression and the allocation.
    pub call_edges: usize,
    /// True if the site is cold: it runs only on the way to a panic or an `Err` return, or calls
    /// a `#[cold]` function (`--ignore-cold` leaves it out).
    #[serde(default)]
    pub cold: bool,
}

/// Structured per-function effect summary entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the fields of the JSON report format, each an independent fact"
)]
pub struct FunctionReportEntry {
    /// The instance key of the function.
    pub key: String,
    /// The name of the function in diagnostics.
    pub display_name: String,
    /// The function belongs to the analyzed crate.
    pub is_local: bool,
    /// The heap effects of the function.
    pub effects: EffectSummary,
    #[serde(default)]
    /// The auxiliary effects of the function.
    pub extended_effects: ExtendedEffects,
    /// The function provably neither allocates nor reallocates, and has no unknown effect. A
    /// deallocation (the drop of an owned heap value) does not count, as for `--deny-alloc`;
    /// `effects` shows it.
    pub allocation_free: bool,
    /// True if the function allocates nothing outside cold paths (`--ignore-cold` gates on it).
    #[serde(default)]
    pub hot_allocation_free: bool,
    #[serde(default)]
    /// A `--assert-alloc-free` query names the function.
    pub asserted_alloc_free: bool,
    /// The frames of the primary witness, when the function may allocate.
    pub primary_witness: Option<Vec<String>>,
    /// The source location of each frame of `primary_witness` (see
    /// `ExprReportEntry::witness_locations`).
    #[serde(default)]
    pub primary_witness_locations: Option<Vec<Option<String>>>,
    /// The shortest witness to a call whose effects are unknown, when `effects.incomplete`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown_witness: Option<UnknownWitness>,
    /// Why `effects` are incomplete: `type_parameter` for a polymorphic body whose unknowns are
    /// all calls through its type parameters, which each instance resolves; else `unresolved`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete_reason: Option<IncompleteReason>,
    /// The canonical path of the generic function, on its polymorphic body when that is
    /// incomplete only through its type parameters and on the instances of that body:
    /// `--assert-alloc-free` checks the body through its instances.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generic_def: Option<String>,
}

/// The shortest path from a function to a call whose effects are unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnknownWitness {
    /// The frames, from the function to the unknown call.
    pub frames: Vec<String>,
    /// The source location of each frame (see `ExprReportEntry::witness_locations`).
    pub locations: Vec<Option<String>>,
    /// Why the effects of the call are unknown, such as `unresolved dynamic dispatch`.
    pub condition: String,
}

impl FunctionReportEntry {
    /// Returns true if the function satisfies an allocation-free check under `ignore_cold`.
    #[must_use]
    pub const fn is_allocation_free(&self, ignore_cold: bool) -> bool {
        self.allocation_free || (ignore_cold && self.hot_allocation_free)
    }
}

/// The effects of a local function as its report entry and its allocation-free assertions see
/// them. An `async fn` item only builds its future; the coroutine body runs when the future is
/// polled, so the item holds the effects of the body too.
#[derive(Debug, Clone, Copy)]
pub struct FunctionEffects<'a> {
    /// The summary of the function itself.
    pub summary: &'a FunctionSummary,
    /// The heap effects, with those of the coroutine body.
    pub effects: EffectSummary,
    /// The heap effects outside cold paths, with those of the coroutine body.
    pub hot_effects: EffectSummary,
    /// The auxiliary effects, with those of the coroutine body.
    pub extended_effects: ExtendedEffects,
    /// The primary allocation site of the function or of its coroutine body.
    pub primary_site: Option<&'a AllocationSite>,
    /// The shortest path to an unknown call of the function, else of its coroutine body.
    pub unknown_site: Option<&'a UnknownSite>,
    /// Why the function, else its coroutine body, is incomplete.
    pub incomplete_reason: Option<IncompleteReason>,
}

impl<'a> FunctionEffects<'a> {
    /// The effects of the function of `node`, with those of the coroutine body that
    /// `async_bodies` gives for it; none for a node without a summary.
    #[must_use]
    pub fn of(
        result: &'a AnalysisResult,
        node: NodeId,
        async_bodies: &FxHashMap<NodeId, NodeId>,
    ) -> Option<Self> {
        let summary = result.summaries.get(&node)?;
        let mut function = Self {
            summary,
            effects: summary.effects,
            hot_effects: summary.hot_effects,
            extended_effects: summary.extended_effects,
            primary_site: summary.primary_site.as_ref(),
            unknown_site: summary.unknown_site.as_ref(),
            incomplete_reason: summary.incomplete_reason,
        };
        if let Some(body) = async_bodies
            .get(&node)
            .and_then(|body| result.summaries.get(body))
        {
            // The body runs only if the future is polled.
            function.effects = function.effects.seq_conditional(body.effects);
            function.hot_effects = function.hot_effects.seq_conditional(body.hot_effects);
            function.extended_effects |= body.extended_effects;
            if let Some(site) = &body.primary_site
                && function
                    .primary_site
                    .is_none_or(|own| site_priority(site) < site_priority(own))
            {
                function.primary_site = Some(site);
            }
            if function.unknown_site.is_none() {
                function.unknown_site = body.unknown_site.as_ref();
            }
            // An unresolved call of either makes the item unresolved.
            function.incomplete_reason = match (function.incomplete_reason, body.incomplete_reason)
            {
                (Some(IncompleteReason::Unresolved), _)
                | (_, Some(IncompleteReason::Unresolved)) => Some(IncompleteReason::Unresolved),
                (own, body) => own.or(body),
            };
        }
        Some(function)
    }

    /// Returns true if the function satisfies an allocation-free check under `ignore_cold`: it
    /// neither allocates nor reallocates (a deallocation does not count) and has no unknown effect.
    #[must_use]
    pub fn is_allocation_free(&self, ignore_cold: bool) -> bool {
        self.effects.is_alloc_and_realloc_free()
            || (ignore_cold && self.hot_effects.is_alloc_and_realloc_free())
    }
}

/// Complete structured crate analysis report serialized as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrateReport {
    /// The version of the report format.
    pub schema_version: u32,
    /// The crate.
    pub crate_name: String,
    /// True if this report was produced for a binary target rather than a library target.
    #[serde(default)]
    pub is_bin: bool,
    /// The local functions.
    pub functions: Vec<FunctionReportEntry>,
    /// The instances of generic functions of other crates that the crate analyzed, of those whose
    /// polymorphic body is incomplete only through its type parameters (see
    /// `FunctionReportEntry::generic_def`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instances: Vec<FunctionReportEntry>,
    /// The expression-level diagnostics.
    pub diagnostics: Vec<ExprReportEntry>,
}

/// Per-crate diagnostic and function tallies shared by summary and diff reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CrateCounts {
    pub(crate) funcs: usize,
    pub(crate) free: usize,
    pub(crate) direct: usize,
    pub(crate) cond: usize,
    pub(crate) trans: usize,
    pub(crate) unknown: usize,
}

impl CrateCounts {
    pub(crate) const fn alloc_diags(self) -> usize {
        self.direct + self.cond + self.trans
    }

    pub(crate) const fn direct_cond(self) -> usize {
        self.direct + self.cond
    }
}

impl CrateReport {
    /// Tallies functions and diagnostics for this crate (evaluating `free` against hot paths when
    /// `ignore_cold` is set).
    #[must_use]
    pub(crate) fn counts(&self, ignore_cold: bool) -> CrateCounts {
        let mut c = CrateCounts {
            funcs: self.functions.len(),
            free: self
                .functions
                .iter()
                .filter(|f| f.is_allocation_free(ignore_cold))
                .count(),
            ..CrateCounts::default()
        };
        for d in &self.diagnostics {
            match d.category {
                LintCategory::HeapAllocation | LintCategory::HeapReallocation => c.direct += 1,
                LintCategory::HeapConditionalAllocation => c.cond += 1,
                LintCategory::HeapTransitiveAllocation => c.trans += 1,
                LintCategory::HeapUnknownEffect => c.unknown += 1,
                LintCategory::HeapDeallocation => {}
            }
        }
        c
    }

    #[must_use]
    /// The report of every local function of `graph`.
    pub fn build(
        crate_name: impl Into<String>,
        graph: &CallGraph,
        result: &AnalysisResult,
    ) -> Self {
        let empty = rustc_hash::FxHashSet::default();
        Self::build_with_options(
            crate_name,
            graph,
            result,
            &empty,
            &empty,
            &FxHashMap::default(),
            &[],
            DiagnosticFilter::default(),
        )
    }

    #[must_use]
    /// The report of the local functions of `graph` except `skip_nodes` and of the
    /// `polymorphic_body_instances` of other crates' functions, marking those of
    /// `asserted_alloc_free_nodes`, giving each `async fn` item the effects of its coroutine body
    /// in `async_bodies` ([`FunctionEffects`]), and applying `filter` before span deduplication
    /// so JSON/SARIF diagnostics match terminal emission identically.
    pub fn build_with_options(
        crate_name: impl Into<String>,
        graph: &CallGraph,
        result: &AnalysisResult,
        skip_nodes: &rustc_hash::FxHashSet<NodeId>,
        asserted_alloc_free_nodes: &rustc_hash::FxHashSet<NodeId>,
        async_bodies: &FxHashMap<NodeId, NodeId>,
        polymorphic_body_instances: &[NodeId],
        filter: DiagnosticFilter,
    ) -> Self {
        let local = || {
            graph
                .nodes()
                .iter()
                .filter(|node| node.is_local && !skip_nodes.contains(&node.id))
                .filter_map(|node| {
                    Some((node, FunctionEffects::of(result, node.id, async_bodies)?))
                })
        };
        // The local polymorphic bodies that their instances resolve.
        let type_parameter_bodies: rustc_hash::FxHashSet<&str> = local()
            .filter(|(node, function)| {
                node.is_polymorphic
                    && function.incomplete_reason == Some(IncompleteReason::TypeParameter)
            })
            .map(|(node, _)| node.cache_key.as_str())
            .collect();
        let functions = local()
            .map(|(node, function)| {
                let generic_def = (node.is_generic
                    && type_parameter_bodies.contains(node.cache_key.as_str()))
                .then(|| node.cache_key.clone());
                let asserted = asserted_alloc_free_nodes.contains(&node.id);
                function_entry(node, &function, result, asserted, generic_def)
            })
            .collect();
        let instances = polymorphic_body_instances
            .iter()
            .filter_map(|&id| {
                let node = graph.node(id);
                let function = FunctionEffects::of(result, id, async_bodies)?;
                Some(function_entry(
                    node,
                    &function,
                    result,
                    false,
                    Some(node.cache_key.clone()),
                ))
            })
            .collect();

        // Deduplicate macro-expanded call edges mapped to the same user span by keeping the
        // highest-priority allocation site (using the same canonical `site_priority` ordering as
        // `heapguard-analysis` and `heapguard-lint`).
        let mut best_by_span: FxHashMap<(&str, u32, u32), usize> = FxHashMap::default();
        let mut selected: Vec<(
            &heapguard_analysis::CallEdge,
            &heapguard_analysis::AllocationSite,
        )> = Vec::new();
        for edge in graph.edges() {
            let caller = graph.node(edge.caller);
            if !caller.is_local || skip_nodes.contains(&caller.id) {
                continue;
            }
            let Some(site) = result.edge_sites.get(&edge.id) else {
                continue;
            };
            if !filter.allows(LintCategory::from_allocation_kind(site.kind), site.cold) {
                continue;
            }
            if site.span.is_dummy() {
                selected.push((edge, site));
                continue;
            }
            let key = (
                site.span.file.as_str(),
                site.span.byte_start,
                site.span.byte_end,
            );
            if let Some(&slot) = best_by_span.get(&key) {
                if site_priority(site) < site_priority(selected[slot].1) {
                    selected[slot] = (edge, site);
                }
            } else {
                let slot = selected.len();
                best_by_span.insert(key, slot);
                selected.push((edge, site));
            }
        }

        let mut diagnostics = Vec::with_capacity(selected.len());
        for (edge, site) in selected {
            let caller = graph.node(edge.caller);
            let proj: ProjectedDiagnostic = project_site(site, &result.witnesses);
            let (witness, witness_locations) = witness_entries(result.witnesses.get(site.witness));
            diagnostics.push(ExprReportEntry {
                function: caller.display_name.clone(),
                span: site.span.clone(),
                category: proj.category,
                headline: proj.headline,
                witness,
                witness_locations,
                witness_tree: proj.witness_tree,
                condition: proj.condition_note,
                size: proj.size_note,
                call_edges: proj.call_edges,
                cold: site.cold,
            });
        }

        Self {
            schema_version: SCHEMA_VERSION,
            crate_name: crate_name.into(),
            is_bin: false,
            functions,
            instances,
            diagnostics,
        }
    }

    /// Reads every `*.json` crate report in `dir`, sorted deterministically by `(crate_name, is_bin)`.
    ///
    /// # Errors
    ///
    /// When the directory or any JSON report inside it cannot be read or parsed.
    pub fn load_dir(dir: &Path) -> Result<Vec<Self>, JsonFileError> {
        let mut crates: Vec<Self> = json::load_dir(dir)?;
        crates.sort_by(|a, b| {
            a.crate_name
                .cmp(&b.crate_name)
                .then(a.is_bin.cmp(&b.is_bin))
        });
        Ok(crates)
    }

    /// Reads the JSON file of `path`.
    ///
    /// # Errors
    ///
    /// When the file cannot be read or does not hold this document.
    pub fn load_json(path: &Path) -> Result<Self, JsonFileError> {
        json::load(path)
    }

    /// Writes the document to `path` as JSON, creating its directory.
    ///
    /// # Errors
    ///
    /// When the directory or the file cannot be written.
    pub fn save_json(&self, path: &Path) -> Result<(), JsonFileError> {
        json::save(self, path)
    }
}

/// The report entry of a function or an instance.
fn function_entry(
    node: &FunctionNode,
    function: &FunctionEffects<'_>,
    result: &AnalysisResult,
    asserted_alloc_free: bool,
    generic_def: Option<String>,
) -> FunctionReportEntry {
    let primary = function
        .primary_site
        .map(|site| witness_entries(result.witnesses.get(site.witness)));
    let (primary_witness, primary_witness_locations) = primary.unzip();
    let unknown_witness = function.unknown_site.map(|unknown| {
        let (frames, locations) = witness_entries(result.witnesses.get(unknown.witness));
        UnknownWitness {
            frames,
            locations,
            condition: unknown.condition.short_label().to_owned(),
        }
    });
    FunctionReportEntry {
        key: function.summary.key.clone(),
        display_name: function.summary.display_name.clone(),
        is_local: node.is_local,
        effects: function.effects,
        extended_effects: function.extended_effects,
        allocation_free: function.effects.is_alloc_and_realloc_free(),
        hot_allocation_free: function.hot_effects.is_alloc_and_realloc_free(),
        asserted_alloc_free,
        primary_witness,
        primary_witness_locations,
        unknown_witness,
        incomplete_reason: function.incomplete_reason,
        generic_def,
    }
}

/// The frame names of a witness and the location of each, `file:line:col`.
fn witness_entries(witness: &Witness) -> (Vec<String>, Vec<Option<String>>) {
    witness
        .frames
        .iter()
        .map(|frame| {
            let location = frame
                .span
                .as_ref()
                .filter(|span| !span.is_dummy())
                .map(|span| format!("{}:{}:{}", span.file, span.line, span.col));
            (frame.function_name.clone(), location)
        })
        .unzip()
}

/// The span of a `file:line:col` location of [`witness_entries`], without the byte offsets: they
/// belong to the source map of the crate that wrote the location.
fn parse_location(location: &str) -> Option<SourceSpan> {
    let mut parts = location.rsplitn(3, ':');
    let col = parts.next()?.parse().ok()?;
    let line = parts.next()?.parse().ok()?;
    let file = parts.next()?;
    Some(SourceSpan {
        file: file.to_owned(),
        line,
        col,
        byte_start: 0,
        byte_end: 0,
    })
}

/// How a query names functions: `--assert-alloc-free` (`Exact`), `--assert-alloc-free-prefix`
/// (`Prefix`), `inspect` (`Substring`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionMatch {
    /// The whole path of the function: its display name (`parser::Frame::decode`,
    /// `<Heap as Source>::size`), optionally after its crate name, with or without its generic
    /// arguments (`Disassembler::decode_at` names `Disassembler::<A, D>::decode_at::<S>`).
    Exact,
    /// The path and every path below it (`dataflow::worklist` names
    /// `dataflow::worklist::Worklist::insert`, not `dataflow::worklists::run`).
    Prefix,
    /// Every function whose display name contains the query.
    Substring,
}

impl FunctionMatch {
    fn matches(
        self,
        crate_name: &str,
        func: &FunctionReportEntry,
        query: &str,
        query_path: &str,
    ) -> bool {
        if self == Self::Substring {
            return func.display_name.contains(query) || func.key == query;
        }
        let path = strip_generic_args(&func.display_name);
        let candidates = [
            format!("{crate_name}::{}", func.display_name),
            format!("{crate_name}::{path}"),
            path,
        ];
        let mut candidates = candidates
            .iter()
            .map(String::as_str)
            .chain([func.display_name.as_str(), func.key.as_str()]);
        let names = |name: &str, q: &str| match self {
            Self::Prefix => name
                .strip_prefix(q)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with("::")),
            _ => name == q,
        };
        candidates.any(|name| names(name, query) || names(name, query_path))
    }
}

/// `path` without its generic arguments `::<..>` (`Vec::<u8>::push` is `Vec::push`).
fn strip_generic_args(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(start) = rest.find("::<") {
        out.push_str(&rest[..start]);
        let mut depth = 0usize;
        let mut end = rest.len();
        let bytes = rest.as_bytes();
        let mut i = start + 2;
        while i < bytes.len() {
            match bytes[i] {
                b'<' => depth += 1,
                // `->` of a function type is not a closing bracket.
                b'>' if bytes[i - 1] != b'-' => {
                    depth -= 1;
                    if depth == 0 {
                        end = i + 1;
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Aggregated multi-crate workspace analysis report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceReport {
    /// The version of the report format.
    pub schema_version: u32,
    /// The report of each crate.
    pub crates: Vec<CrateReport>,
}

impl WorkspaceReport {
    #[must_use]
    /// The report of `crates`.
    pub fn from_crates(crates: Vec<CrateReport>) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            crates,
        }
    }

    /// Removes diagnostics excluded by `filter` (`--ignore-cold` / `--no-unknown`).
    pub fn apply_filter(&mut self, filter: DiagnosticFilter) {
        if !filter.ignore_cold && !filter.no_unknown {
            return;
        }
        for crate_rep in &mut self.crates {
            crate_rep
                .diagnostics
                .retain(|d| filter.allows(d.category, d.cold));
        }
    }

    /// The functions across the workspace that `query` names, as `mode` matches it.
    #[must_use]
    pub fn find_functions(
        &self,
        query: &str,
        mode: FunctionMatch,
    ) -> Vec<(&str, &FunctionReportEntry)> {
        let query_path = strip_generic_args(query);
        let mut out = Vec::new();
        for c in &self.crates {
            for f in &c.functions {
                if mode.matches(&c.crate_name, f, query, &query_path) {
                    out.push((c.crate_name.as_str(), f));
                }
            }
        }
        out
    }

    /// The instances that the workspace analyzed of `body`, a polymorphic body that is incomplete
    /// only through its type parameters: those of its own crate and those that other crates
    /// list, each with the crate whose report holds it. Empty for any other function. A
    /// polymorphic instance with the same status, such as the call of the body from another
    /// generic function, is left out: its own instances are listed.
    #[must_use]
    pub fn instances_of(&self, body: &FunctionReportEntry) -> Vec<(&str, &FunctionReportEntry)> {
        let (Some(IncompleteReason::TypeParameter), Some(def)) =
            (body.incomplete_reason, body.generic_def.as_deref())
        else {
            return Vec::new();
        };
        self.crates
            .iter()
            .flat_map(|c| {
                c.functions
                    .iter()
                    .chain(&c.instances)
                    .map(move |f| (c.crate_name.as_str(), f))
            })
            .filter(|(_, f)| {
                f.generic_def.as_deref() == Some(def)
                    && f.incomplete_reason != Some(IncompleteReason::TypeParameter)
            })
            .collect()
    }

    /// Reads the JSON file of `path`.
    ///
    /// # Errors
    ///
    /// When the file cannot be read or does not hold this document.
    pub fn load_json(path: &Path) -> Result<Self, JsonFileError> {
        json::load(path)
    }

    /// Writes the document to `path` as JSON, creating its directory.
    ///
    /// # Errors
    ///
    /// When the directory or the file cannot be written.
    pub fn save_json(&self, path: &Path) -> Result<(), JsonFileError> {
        json::save(self, path)
    }
}

/// Serializable cross-crate summary cache used by `--mode cached` and `--closed-world`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrateSummaryCache {
    /// The version of the cache format.
    pub schema_version: u32,
    /// The crate.
    pub crate_name: String,
    /// The stable crate id of the crate (`StableCrateId`), which tells it from another crate of
    /// the same name.
    #[serde(default)]
    pub stable_crate_id: u64,
    /// The summary of each function by its cache key.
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
    /// The stable crate id of the crate that defines the trait.
    #[serde(default)]
    pub trait_crate: u64,
    /// The stable crate id of the crate that defines the impl.
    #[serde(default)]
    pub impl_crate: u64,
    /// True if this impl is a non-delegating blanket impl (`impl<T: ...> Trait for T`),
    /// which prevents sound closed-world enumeration.
    #[serde(default)]
    pub is_non_delegating_blanket: bool,
    /// The summary of the method.
    pub summary: CachedFunctionSummary,
}

/// Merged workspace-wide Class Hierarchy Analysis (CHA) index used by `--closed-world`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceChaIndex {
    /// The version of the index format.
    pub schema_version: u32,
    /// The stable crate ids of the crates whose caches the index merges: the crates of the
    /// workspace. Only a trait that one of them defines is closed; a trait of another crate may
    /// have impls in any crate.
    #[serde(default)]
    pub workspace_crates: BTreeSet<u64>,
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
        let mut workspace_crates = BTreeSet::new();
        for cache in caches {
            workspace_crates.insert(cache.stable_crate_id);
            for (trait_method_key, entries) in &cache.trait_impls {
                let bucket = merged.entry(trait_method_key.as_str()).or_default();
                for entry in entries {
                    bucket.insert(entry.impl_cache_key.as_str(), entry);
                }
            }
        }
        let trait_impls = merged
            .into_iter()
            .map(|(k, map)| (k.to_owned(), map.into_values().cloned().collect()))
            .collect();
        Self {
            schema_version: SCHEMA_VERSION,
            workspace_crates,
            trait_impls,
            open_traits,
        }
    }

    /// Returns true if the user keeps the trait open (`--open-trait` patterns).
    #[must_use]
    pub fn is_trait_open(&self, trait_method_cache_key: &str, trait_def_path: &str) -> bool {
        self.open_traits.iter().any(|pat| {
            let p = pat.trim();
            !p.is_empty()
                && (path_matches_segment(trait_method_cache_key, p)
                    || path_matches_segment(trait_def_path, p))
        })
    }

    /// Look up closed-world candidate impls for a canonical trait-method key.
    /// Returns `None` if the user keeps the trait open, a crate outside the workspace defines it
    /// (its impls in other crates are unknown), or it has no known impls or a non-delegating
    /// blanket impl.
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
        if entries.is_empty()
            || entries.iter().any(|e| {
                e.is_non_delegating_blanket || !self.workspace_crates.contains(&e.trait_crate)
            })
        {
            return None;
        }
        Some(entries.as_slice())
    }

    /// Effect-only fingerprint used to detect fixed-point convergence across Pass 2 iterations.
    #[must_use]
    #[expect(
        clippy::type_complexity,
        reason = "internal fixed-point comparison tuple over impl cache key, effects, hot effects, extended effects, and predicate"
    )]
    pub fn effect_fingerprint(
        &self,
    ) -> BTreeMap<
        String,
        Vec<(
            String,
            EffectSummary,
            Option<EffectSummary>,
            ExtendedEffects,
            AbstractPredicate,
        )>,
    > {
        self.trait_impls
            .iter()
            .map(|(k, entries)| {
                let sig = entries
                    .iter()
                    .map(|e| {
                        (
                            e.impl_cache_key.clone(),
                            e.summary.effects,
                            e.summary.hot_effects,
                            e.summary.extended_effects,
                            e.summary.predicate.clone(),
                        )
                    })
                    .collect();
                (k.clone(), sig)
            })
            .collect()
    }

    /// Reads the JSON file of `path`.
    ///
    /// # Errors
    ///
    /// When the file cannot be read or does not hold this document.
    pub fn load_json(path: &Path) -> Result<Self, JsonFileError> {
        json::load(path)
    }

    /// Writes the document to `path` as JSON, creating its directory.
    ///
    /// # Errors
    ///
    /// When the directory or the file cannot be written.
    pub fn save_json(&self, path: &Path) -> Result<(), JsonFileError> {
        json::save(self, path)
    }
}

/// Returns true if `needle` matches one or more complete `::`-delimited segments inside `path`.
fn path_matches_segment(path: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = path[start..].find(needle) {
        let idx = start + rel;
        let end = idx + needle.len();
        let left_ok = idx == 0 || path[..idx].ends_with("::");
        let right_ok = end == path.len() || path[end..].starts_with("::");
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// The summary of one function of another crate, as a cache holds it.
pub struct CachedFunctionSummary {
    /// The name of the function in diagnostics.
    pub display_name: String,
    #[serde(default)]
    /// The uninstantiated path of the function.
    pub def_path: String,
    /// The heap effects of the function.
    pub effects: EffectSummary,
    /// `effects` outside cold paths (`None` in caches that predate it: all hot).
    #[serde(default)]
    pub hot_effects: Option<EffectSummary>,
    #[serde(default)]
    /// The auxiliary effects of the function.
    pub extended_effects: ExtendedEffects,
    /// The frames of the primary witness.
    pub witness_frames: Vec<String>,
    /// The source location (`file:line:col`) of each frame of `witness_frames` (see
    /// `ExprReportEntry::witness_locations`); empty in caches that predate it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub witness_locations: Vec<Option<String>>,
    /// The call edges between the function and the allocation.
    pub call_edges: usize,
    /// The predicate of the primary site (`Unknown` in caches that predate this field).
    #[serde(default)]
    pub predicate: AbstractPredicate,
    /// Why `effects` are incomplete (`None` when they are complete, and in caches that predate
    /// this field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete_reason: Option<IncompleteReason>,
}

impl CachedFunctionSummary {
    /// Builds a cached summary entry from an analyzed node summary.
    #[must_use]
    pub fn from_node_summary(
        def_path: String,
        sum: &heapguard_analysis::FunctionSummary,
        witnesses: &heapguard_analysis::WitnessStore,
    ) -> Self {
        let ((witness_frames, witness_locations), call_edges, predicate) = match &sum.primary_site {
            Some(site) => (
                witness_entries(witnesses.get(site.witness)),
                site.call_edges,
                site.condition.clone(),
            ),
            None => ((Vec::new(), Vec::new()), 0, AbstractPredicate::Unknown),
        };
        Self {
            display_name: sum.display_name.clone(),
            def_path,
            effects: sum.effects,
            hot_effects: Some(sum.hot_effects),
            extended_effects: sum.extended_effects,
            witness_frames,
            witness_locations,
            call_edges,
            predicate,
            incomplete_reason: sum.incomplete_reason,
        }
    }

    /// The witness to splice below the frame of the function in a crate that calls it: the
    /// location of the first frame, where the function itself makes the next call, and the frames
    /// after it. The first frame names the function as its own crate does, so it is left out.
    #[must_use]
    pub fn witness_tail(&self) -> (Option<SourceSpan>, Vec<WitnessFrame>) {
        let location = |idx: usize| {
            self.witness_locations
                .get(idx)
                .and_then(Option::as_deref)
                .and_then(parse_location)
        };
        let tail = self
            .witness_frames
            .iter()
            .enumerate()
            .skip(1)
            .map(|(idx, name)| WitnessFrame {
                function_name: name.clone(),
                span: location(idx),
                note: None,
            })
            .collect();
        (location(0), tail)
    }
}

impl CrateSummaryCache {
    #[must_use]
    /// The cache of the local functions of `graph` in the crate `crate_name` with the stable crate
    /// id `stable_crate_id`.
    pub fn from_analysis(
        crate_name: impl Into<String>,
        stable_crate_id: u64,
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
                let entry = CachedFunctionSummary::from_node_summary(
                    node.def_path.clone(),
                    sum,
                    &result.witnesses,
                );
                // Store under canonical DefPath cache_key (invariant across `pub use` re-exports),
                // local key, and crate-qualified key for reliable cross-crate resolution!
                let already_qualified = sum
                    .key
                    .strip_prefix(crate_name.as_str())
                    .is_some_and(|rest| rest.starts_with("::"));
                // The canonical path of a generic function names its polymorphic body, not one of
                // its instances: the walk registers each local function with its own parameters
                // before any instance, so the first node of a path holds it.
                let need_cache_key = !node.cache_key.is_empty() && node.cache_key != sum.key;
                if need_cache_key {
                    summaries
                        .entry(node.cache_key.clone())
                        .or_insert_with(|| entry.clone());
                }
                if already_qualified {
                    summaries.insert(sum.key.clone(), entry);
                } else {
                    summaries.insert(sum.key.clone(), entry.clone());
                    let mut qualified = String::with_capacity(crate_name.len() + 2 + sum.key.len());
                    qualified.push_str(&crate_name);
                    qualified.push_str("::");
                    qualified.push_str(&sum.key);
                    summaries.insert(qualified, entry);
                }
            }
        }
        Self {
            schema_version: SCHEMA_VERSION,
            crate_name,
            stable_crate_id,
            summaries,
            trait_impls: BTreeMap::new(),
            unresolved_virtual_methods: Vec::new(),
        }
    }

    /// Loads every readable `*.json` summary cache in `dir`.
    #[must_use]
    pub fn load_dir(dir: &Path) -> Vec<Self> {
        json::load_dir_best_effort(dir)
    }

    /// Reads the JSON file of `path`.
    ///
    /// # Errors
    ///
    /// When the file cannot be read or does not hold this document.
    pub fn load_json(path: &Path) -> Result<Self, JsonFileError> {
        json::load(path)
    }

    /// Writes the document to `path` as JSON, creating its directory.
    ///
    /// # Errors
    ///
    /// When the directory or the file cannot be written.
    pub fn save_json(&self, path: &Path) -> Result<(), JsonFileError> {
        json::save(self, path)
    }
}
