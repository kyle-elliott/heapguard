//! The JSON reports of a crate and a workspace, the summary caches of crates, and the workspace
//! index of trait implementations.

use crate::config::SCHEMA_VERSION;
use crate::crate_id::{CrateId, TargetKind};
use crate::diagnostic::{ProjectedDiagnostic, project_site};
use crate::json::{self, JsonFileError};
use heapguard_analysis::{
    AllocationSite, AnalysisResult, CallEdge, CallGraph, FunctionNode, FunctionSummary,
    IncompleteReason, ItemId, NameRenderer, NodeId, SourceSpan, UnknownSite, Witness,
    site_priority,
};
use heapguard_models::{EffectSummary, ExtendedEffects};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::path::Path;

mod cache;

pub use cache::{
    CachedFunctionSummary, CachedUnknown, CrateSummaryCache, MAX_WORKSPACE_CHA_TARGETS,
    TraitImplSummary, UnresolvedTraitMethod, WorkspaceChaIndex, open_trait_matches,
};

/// Structured expression-level diagnostic entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExprReportEntry {
    /// The function that holds the expression.
    pub function: String,
    /// The location of the expression.
    pub span: SourceSpan,
    /// The diagnostic as the terminal shows it, its fields inline in the JSON entry.
    #[serde(flatten)]
    pub diagnostic: ProjectedDiagnostic,
    /// The frames of the witness, from the function to the allocation.
    pub witness: Vec<String>,
    /// The source location (`file:line:col`) of each frame of `witness`: where it calls the next
    /// frame. `None` for frames without one (allocator models, opaque callees).
    #[serde(default)]
    pub witness_locations: Vec<Option<String>>,
}

/// Structured per-function effect summary entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the fields of the JSON report format, each an independent fact"
)]
pub struct FunctionReportEntry {
    /// The canonical path of the function, crate-relative for a function of the analyzed crate
    /// (`scan::count::<u8>`, `<Frame as Decode>::decode`), unique in the report of its crate.
    pub key: String,
    /// The name of the function in a report of schema 1, which its diagnostics name it by; never
    /// written.
    #[serde(rename = "display_name", default, skip_serializing)]
    pub legacy_display_name: Option<String>,
    /// The function belongs to the analyzed crate.
    pub is_local: bool,
    /// The heap effects of the function.
    pub effects: EffectSummary,
    /// The heap effects of the function outside cold paths, when they differ from `effects`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hot_effects: Option<EffectSummary>,
    #[serde(default)]
    /// The auxiliary effects of the function.
    pub extended_effects: ExtendedEffects,
    /// The function provably neither allocates nor reallocates, and has no unknown effect
    /// ([`FunctionEffects::is_allocation_free`]). A deallocation (the drop of an owned heap value)
    /// does not count, as for `--deny-alloc`; `effects` shows it.
    pub allocation_free: bool,
    /// True if the function allocates nothing outside cold paths (`--ignore-cold` gates on it).
    #[serde(default)]
    pub hot_allocation_free: bool,
    #[serde(default)]
    /// The function carries an in-source allocation-free marker (`/// @heapguard:alloc_free` or
    /// `#[doc(alias = "heapguard::alloc_free")]`, [`ReportNodes::asserted_alloc_free`]); a
    /// `--assert-alloc-free` query does not set it.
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
    /// The id of the generic function in the run that wrote the report, on its polymorphic body
    /// when that is incomplete only through its type parameters and on the instances of that body:
    /// `--assert-alloc-free` checks the body through its instances.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generic_item: Option<ItemId>,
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
    /// Returns true if the function satisfies an allocation-free check under `ignore_cold`, as
    /// [`FunctionEffects::is_allocation_free`] decided it.
    #[must_use]
    pub const fn is_allocation_free(&self, ignore_cold: bool) -> bool {
        self.allocation_free || (ignore_cold && self.hot_allocation_free)
    }

    /// The heap effects that an allocation-free check under `ignore_cold` reads: those outside
    /// cold paths under `ignore_cold`, else all.
    #[must_use]
    pub const fn checked_effects(&self, ignore_cold: bool) -> EffectSummary {
        match self.hot_effects {
            Some(hot) if ignore_cold => hot,
            _ => self.effects,
        }
    }
}

/// Whether an allocation-free assertion checks a function that is not allocation-free itself
/// through its instances: a polymorphic body whose only unknowns are calls through its type
/// parameters (`incomplete_reason`), and that neither allocates nor reallocates apart from them
/// (`effects`, those that the assertion reads). A body that does fails whatever its type
/// parameters do (kyle-elliott/heapguard#34).
#[must_use]
pub const fn checks_through_instances(
    incomplete_reason: Option<IncompleteReason>,
    effects: EffectSummary,
) -> bool {
    matches!(incomplete_reason, Some(IncompleteReason::TypeParameter))
        && !effects.may.allocates_or_reallocates()
}

/// Whether an allocation-free assertion holds for a body that it checks through its instances
/// ([`checks_through_instances`]): when at least one of its instances was analyzed and each holds
/// (`instances_hold`). `cargo heapguard` passes the instances of the workspace
/// ([`WorkspaceReport::instances_of`]); the lint passes those of the crate.
#[must_use]
pub fn holds_through_instances(instances_hold: impl IntoIterator<Item = bool>) -> bool {
    let mut analyzed = false;
    instances_hold.into_iter().all(|holds| {
        analyzed = true;
        holds
    }) && analyzed
}

/// The part of the keys of the report ([`CrateReport::build`]) that the names of a crate analysis
/// do not hold, which the compiler side prints for the reported functions only.
pub trait ReportKeys {
    /// What the key of the function of `node` adds to its name to tell it apart from another node
    /// of that name, if anything: the functions that the caller of a 1-CFA specialization passes.
    fn key_suffix(&self, node: NodeId) -> Option<String>;
}

/// The nodes of a crate analysis that shape its report ([`CrateReport::build`]).
#[derive(Debug, Clone, Copy)]
pub struct ReportNodes<'a> {
    /// The local functions that the report leaves out.
    pub skip: &'a rustc_hash::FxHashSet<NodeId>,
    /// The local functions with an in-source allocation-free assertion.
    pub asserted_alloc_free: &'a rustc_hash::FxHashSet<NodeId>,
    /// The coroutine body of each local `async fn` or `gen fn` item and of each instance of one,
    /// by the node of the item or instance.
    pub async_bodies: &'a FxHashMap<NodeId, NodeId>,
    /// The instances of other crates' polymorphic bodies that the crate analyzed.
    pub polymorphic_body_instances: &'a [NodeId],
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

    /// The heap effects that an allocation-free check under `ignore_cold` reads: those outside
    /// cold paths under `ignore_cold`, else all.
    #[must_use]
    pub const fn checked_effects(&self, ignore_cold: bool) -> EffectSummary {
        if ignore_cold {
            self.hot_effects
        } else {
            self.effects
        }
    }
}

/// Complete structured crate analysis report serialized as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrateReport {
    /// The version of the report format.
    pub schema_version: u32,
    /// The crate.
    pub crate_name: String,
    /// The package of the crate; empty in the reports of HeapGuard 0.1.3 and earlier.
    #[serde(default)]
    pub package: String,
    /// The kind of the target of the crate; `lib` in the reports of HeapGuard 0.1.3 and earlier,
    /// where `is_bin` tells a binary.
    #[serde(default)]
    pub target_kind: TargetKind,
    /// True if this report was produced for a binary target rather than a library target.
    #[serde(default)]
    pub is_bin: bool,
    /// The local functions.
    pub functions: Vec<FunctionReportEntry>,
    /// The instances of generic functions of other crates that the crate analyzed, of those whose
    /// polymorphic body is incomplete only through its type parameters (see
    /// `FunctionReportEntry::generic_item`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instances: Vec<FunctionReportEntry>,
    /// The expression-level diagnostics.
    pub diagnostics: Vec<ExprReportEntry>,
    /// How often each rule of `--assume-alloc-free` and `--custom-allocator` of the run matched in
    /// this crate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_matches: Vec<RuleMatches>,
}

/// The option of a rule of the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleFlag {
    /// `--assume-alloc-free`.
    AssumeAllocFree,
    /// `--custom-allocator`.
    Allocator,
    /// `--open-trait`.
    OpenTrait,
}

impl RuleFlag {
    /// The command-line option of the rule.
    #[must_use]
    pub const fn option(self) -> &'static str {
        match self {
            Self::AssumeAllocFree => "--assume-alloc-free",
            Self::Allocator => "--custom-allocator",
            Self::OpenTrait => "--open-trait",
        }
    }
}

/// How often a rule of the user matched in a crate: the callees that a rule of `--assume-alloc-free`
/// trusts and the call sites that it trusts, or the callees that `--custom-allocator` names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleMatches {
    /// The option of the rule.
    pub flag: RuleFlag,
    /// The rule as the user wrote it.
    pub rule: String,
    /// The number of matches.
    pub matches: u32,
}

impl CrateReport {
    #[must_use]
    /// The report of the local functions of `graph` except `nodes.skip` and of the
    /// `nodes.polymorphic_body_instances` of other crates' functions, marking those of
    /// `nodes.asserted_alloc_free`, giving each `async fn` item the effects of its coroutine body
    /// in `nodes.async_bodies` ([`FunctionEffects`]), with a diagnostic for each of
    /// `diagnostic_sites`: those that [`crate::select_diagnostic_sites`] chose for the terminal.
    /// `id` is the crate, and `is_bin` tells a binary crate from a library; `names` renders the
    /// names of the graph, which `keys` completes to the keys of the reported functions.
    #[expect(
        clippy::too_many_arguments,
        reason = "the parts of one crate analysis that its report reads"
    )]
    pub fn build(
        id: CrateId<'_>,
        is_bin: bool,
        graph: &CallGraph,
        result: &AnalysisResult,
        nodes: ReportNodes<'_>,
        diagnostic_sites: &[(&CallEdge, &AllocationSite)],
        names: &NameRenderer<'_>,
        keys: &dyn ReportKeys,
    ) -> Self {
        let ReportNodes {
            skip: skip_nodes,
            asserted_alloc_free: asserted_alloc_free_nodes,
            async_bodies,
            polymorphic_body_instances,
        } = nodes;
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
        let type_parameter_bodies: rustc_hash::FxHashSet<ItemId> = local()
            .filter(|(node, function)| {
                node.is_polymorphic
                    && function.incomplete_reason == Some(IncompleteReason::TypeParameter)
            })
            .filter_map(|(node, _)| node.item)
            .collect();
        let entries = Entries {
            result,
            names,
            keys,
        };
        let functions = local()
            .map(|(node, function)| {
                let generic = node.is_generic
                    && node
                        .item
                        .is_some_and(|item| type_parameter_bodies.contains(&item));
                let asserted = asserted_alloc_free_nodes.contains(&node.id);
                entries.function(node, &function, asserted, generic)
            })
            .collect();
        let instances = polymorphic_body_instances
            .iter()
            .filter_map(|&id| {
                let node = graph.node(id);
                let function = FunctionEffects::of(result, id, async_bodies)?;
                Some(entries.function(node, &function, false, true))
            })
            .collect();

        let diagnostics = diagnostic_sites
            .iter()
            .map(|&(edge, site)| {
                let (witness, witness_locations) =
                    witness_entries(result.witnesses.get(site.witness), names);
                ExprReportEntry {
                    function: names.name(graph.node(edge.caller).name).as_ref().to_owned(),
                    span: site.span.clone(),
                    diagnostic: project_site(site, &result.witnesses, names),
                    witness,
                    witness_locations,
                }
            })
            .collect();

        Self {
            schema_version: SCHEMA_VERSION,
            crate_name: id.crate_name.to_owned(),
            package: id.package.to_owned(),
            target_kind: id.target_kind,
            is_bin,
            functions,
            instances,
            diagnostics,
            rule_matches: Vec::new(),
        }
    }

    /// The identity of the crate.
    #[must_use]
    pub fn id(&self) -> CrateId<'_> {
        CrateId {
            crate_name: &self.crate_name,
            package: &self.package,
            target_kind: self.target_kind,
        }
    }

    /// Reads every `*.json` crate report in `dir`, sorted deterministically by crate name, package
    /// and kind of target.
    ///
    /// # Errors
    ///
    /// When the directory or any JSON report inside it cannot be read or parsed.
    pub fn load_dir(dir: &Path) -> Result<Vec<Self>, JsonFileError> {
        let mut crates: Vec<Self> = json::load_dir(dir)?;
        crates.sort_by(|a, b| a.id().cmp(&b.id()));
        Ok(crates)
    }
}

/// What the entries of the functions of a report read.
struct Entries<'a> {
    result: &'a AnalysisResult,
    names: &'a NameRenderer<'a>,
    keys: &'a dyn ReportKeys,
}

impl Entries<'_> {
    /// The report entry of a function or an instance, with the id of its generic function when
    /// `generic`.
    fn function(
        &self,
        node: &FunctionNode,
        function: &FunctionEffects<'_>,
        asserted_alloc_free: bool,
        generic: bool,
    ) -> FunctionReportEntry {
        let Self {
            result,
            names,
            keys,
        } = *self;
        let primary = function
            .primary_site
            .map(|site| witness_entries(result.witnesses.get(site.witness), names));
        let (primary_witness, primary_witness_locations) = primary.unzip();
        let unknown_witness = function.unknown_site.map(|unknown| {
            let (frames, locations) = witness_entries(result.witnesses.get(unknown.witness), names);
            UnknownWitness {
                frames,
                locations,
                condition: unknown.condition.short_label().to_owned(),
            }
        });
        let mut key = names.name(node.name).as_ref().to_owned();
        if let Some(suffix) = keys.key_suffix(node.id) {
            key.push_str(&suffix);
        }
        FunctionReportEntry {
            key,
            legacy_display_name: None,
            is_local: node.is_local,
            effects: function.effects,
            hot_effects: (function.hot_effects != function.effects).then_some(function.hot_effects),
            extended_effects: function.extended_effects,
            allocation_free: function.is_allocation_free(false),
            hot_allocation_free: function.is_allocation_free(true),
            asserted_alloc_free,
            primary_witness,
            primary_witness_locations,
            unknown_witness,
            incomplete_reason: function.incomplete_reason,
            generic_item: if generic { node.item } else { None },
        }
    }
}

/// The frame names of a witness and the location of each, `file:line:col`.
fn witness_entries(
    witness: &Witness,
    names: &NameRenderer<'_>,
) -> (Vec<String>, Vec<Option<String>>) {
    witness
        .frames
        .iter()
        .map(|frame| {
            let location = frame
                .span
                .as_ref()
                .filter(|span| !span.is_dummy())
                .map(|span| format!("{}:{}:{}", span.file, span.line, span.col));
            (names.frame(frame.name), location)
        })
        .unzip()
}

/// The span of a `file:line:col` location of [`witness_entries`], without the byte offsets, which a
/// location does not hold.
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
    /// The whole path of the function: its key (`parser::Frame::decode`,
    /// `<Heap as Source>::size`), optionally after its crate name, with or without its generic
    /// arguments (`Disassembler::decode_at` names `Disassembler::<A, D>::decode_at::<S>`), written
    /// with any whitespace and lifetimes ([`normalize_path_text`]).
    Exact,
    /// The path and every path below it (`dataflow::worklist` names
    /// `dataflow::worklist::Worklist::insert`, not `dataflow::worklists::run`).
    Prefix,
    /// Every function whose key contains the query.
    Substring,
}

impl FunctionMatch {
    /// Whether `query` ([`normalize_path_text`]), or `query_path`, the query without its generic
    /// arguments, names `func` of the crate `crate_name`.
    fn matches(
        self,
        crate_name: &str,
        func: &FunctionReportEntry,
        query: &str,
        query_path: &str,
    ) -> bool {
        if self == Self::Substring {
            return func.key.contains(query);
        }
        let key = without_whitespace(&func.key);
        let path = strip_generic_args(&key);
        let names = |name: &str, q: &str| match self {
            Self::Prefix => name
                .strip_prefix(q)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with("::")),
            _ => name == q,
        };
        [query, query_path].into_iter().any(|q| {
            let local = q
                .strip_prefix(crate_name)
                .and_then(|rest| rest.strip_prefix("::"));
            [key.as_ref(), path.as_str()]
                .into_iter()
                .any(|name| names(name, q) || local.is_some_and(|local| names(name, local)))
        })
    }
}

/// `text`, a path that the user writes (a function to check, a rule), as the keys spell it and
/// without whitespace: without lifetime arguments (`'_`, `'a`) and the brackets that they leave
/// empty, without the default allocator argument (`, std::alloc::Global`), with the paths of
/// `core` and `alloc` in `std`.
#[must_use]
pub fn normalize_path_text(text: &str) -> String {
    crate::key_syntax::spell(text, crate::key_syntax::KeyForm::Query)
}

/// `text`, a type that rustc names by the source of its bounds (the parameter of an `impl Trait`
/// argument, `impl IntoIterator<Item = &'a u8> + 'static`), as the keys print types: without
/// lifetimes, the default allocator argument and parentheses around `dyn` types, with the paths of
/// `core` and `alloc` in `std` (`impl IntoIterator<Item = &u8>`).
#[must_use]
pub fn spell_type_text(text: &str) -> String {
    crate::key_syntax::spell(text, crate::key_syntax::KeyForm::Type)
}

/// `text` without whitespace; borrowed when it has none.
fn without_whitespace(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains(char::is_whitespace) {
        std::borrow::Cow::Owned(text.chars().filter(|c| !c.is_whitespace()).collect())
    } else {
        std::borrow::Cow::Borrowed(text)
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

    /// The functions across the workspace that `query` names, as `mode` matches it, each with
    /// its crate.
    #[must_use]
    pub fn find_functions(
        &self,
        query: &str,
        mode: FunctionMatch,
    ) -> Vec<(&CrateReport, &FunctionReportEntry)> {
        let query = if mode == FunctionMatch::Substring {
            query.to_owned()
        } else {
            normalize_path_text(query)
        };
        let query_path = strip_generic_args(&query);
        let mut out = Vec::new();
        for c in &self.crates {
            for f in &c.functions {
                if mode.matches(&c.crate_name, f, &query, &query_path) {
                    out.push((c, f));
                }
            }
        }
        out
    }

    /// The name of the crate `krate` in the tables and effect cards: its crate name, with its
    /// package when another crate of the report with that name and kind belongs to another package
    /// (`shared (a1)`), and with its kind when it is no library and another crate of the report
    /// with that name is of another kind (`p (bin)`).
    #[must_use]
    pub fn crate_label(&self, krate: &CrateReport) -> String {
        self.label_of(krate.id())
    }

    /// The label of [`Self::crate_label`] for the crate `id`.
    pub(crate) fn label_of(&self, id: CrateId<'_>) -> String {
        id.label(self.crates.iter().map(CrateReport::id))
    }

    /// The instances that the workspace analyzed of `body`, a polymorphic body that is incomplete
    /// only through its type parameters: those of its own crate and those that other crates
    /// list, each with the crate whose report holds it. Empty for any other function. A
    /// polymorphic instance with the same status, such as the call of the body from another
    /// generic function, is left out: its own instances are listed.
    #[must_use]
    pub fn instances_of(
        &self,
        body: &FunctionReportEntry,
    ) -> Vec<(&CrateReport, &FunctionReportEntry)> {
        let (Some(IncompleteReason::TypeParameter), Some(item)) =
            (body.incomplete_reason, body.generic_item)
        else {
            return Vec::new();
        };
        self.crates
            .iter()
            .flat_map(|c| c.functions.iter().chain(&c.instances).map(move |f| (c, f)))
            .filter(|(_, f)| {
                f.generic_item == Some(item)
                    && f.incomplete_reason != Some(IncompleteReason::TypeParameter)
            })
            .collect()
    }
}

json::json_file_methods!(CrateReport, WorkspaceReport);
