//! The JSON reports of a crate and a workspace, the summary caches of crates, and the workspace
//! index of trait implementations.

use crate::config::SCHEMA_VERSION;
use crate::contract::ContractViolation;
use crate::crate_id::{CrateId, TargetKind};
use crate::diagnostic::{ProjectedDiagnostic, project_site};
use crate::json::{self, JsonFileError};
use heapguard_analysis::{
    AllocationSite, AnalysisResult, CallEdge, CallGraph, ConditionKind, ConditionSite, Contract,
    ContractId, ExtendedSite, FunctionNode, FunctionSummary, ItemId, NameRenderer, NodeId,
    SourceSpan,
    UnknownSite, WitnessFrame, site_priority,
};
use heapguard_models::{EffectSummary, ExtendedEffects};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::path::Path;

mod cache;

pub use cache::{
    CachedCondition, CachedConditionPath, CachedConditionSite, CachedConditions,
    CachedExtendedWitness, CachedFunctionSummary, CachedUnknown, CrateSummaryCache,
    MAX_CACHED_CONDITION_FRAMES, MAX_WORKSPACE_CHA_TARGETS, TraitImplSummary,
    UnresolvedTraitMethod, WorkspaceChaIndex, open_trait_matches,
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
    /// The function comes from a report of schema 2 (HeapGuard 0.2), whose `incomplete_reason`
    /// tells that its only unknowns are calls through its type parameters: the conditions of
    /// schema 3 as unknowns, which [`crate::diff_reports`] compares neither as conditions nor
    /// as unknowns. Never written.
    #[serde(
        rename = "incomplete_reason",
        default,
        deserialize_with = "is_type_parameter_reason",
        skip_serializing
    )]
    pub conditions_not_recorded: bool,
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
    /// The function provably neither allocates nor reallocates, has no unknown effect and no
    /// condition ([`FunctionEffects::is_allocation_free`]). A deallocation (the drop of an owned
    /// heap value) does not count, as for `--deny-alloc`; `effects` shows it.
    pub allocation_free: bool,
    /// True if the function allocates nothing and has no condition outside cold paths
    /// (`--ignore-cold` gates on it).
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
    /// The shortest witness to a call of each witnessed effect of `extended_effects`: an
    /// allocation of a foreign allocator (`FOREIGN_ALLOC`), whose last frame names the allocator.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extended_witnesses: Vec<ExtendedWitness>,
    /// The conditions of a generic function: the calls through its type parameters that each
    /// instance resolves (`<T as std::clone::Clone>::clone`, `drop(T)`). `effects` are the
    /// effects of the function when none of them allocates or is unknown; `allocation_free` is
    /// false while it has one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<ReportCondition>,
    /// The trait contracts that `effects` rest on: the contracts of the `dyn` calls on the paths
    /// of the function that take the effect of a contract in place of an unknown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contracts: Vec<Contract>,
    /// The id of the generic function in the run that wrote the report, on its polymorphic body
    /// when that has conditions and on the monomorphic instances of that body:
    /// [`WorkspaceReport::instances_of`] links them for `--assert-alloc-free`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generic_item: Option<ItemId>,
}

/// The `incomplete_reason` of a function entry of schema 2
/// ([`FunctionReportEntry::conditions_not_recorded`]).
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Schema2IncompleteReason {
    /// Every unknown is a call through a type parameter of a polymorphic body.
    TypeParameter,
    /// Some unknown stays unknown in every instance.
    Unresolved,
}

/// True if the `incomplete_reason` of a function entry of schema 2 is `type_parameter`.
fn is_type_parameter_reason<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<bool, D::Error> {
    Ok(matches!(
        Option::<Schema2IncompleteReason>::deserialize(deserializer)?,
        Some(Schema2IncompleteReason::TypeParameter)
    ))
}

/// A condition of a generic function ([`FunctionReportEntry::conditions`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportCondition {
    /// The call: `<T as std::clone::Clone>::clone`, `drop(T)`.
    pub text: String,
    /// The canonical path of the trait method (`std::clone::Clone::clone`); none for a drop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trait_method: Option<String>,
    /// The type that the condition is on: the self type of the trait method, or the dropped type.
    pub on: String,
    /// The frames from the function to the call.
    pub witness: Vec<String>,
    /// The source location of each frame of `witness` (see
    /// `ExprReportEntry::witness_locations`).
    pub locations: Vec<Option<String>>,
    /// Only cold paths reach the call: `--ignore-cold` leaves it out.
    pub cold: bool,
}

/// The shortest path from a function to a call of one of its witnessed extended effects
/// ([`FunctionReportEntry::extended_witnesses`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtendedWitness {
    /// The effect (`FOREIGN_ALLOC`).
    pub effect: ExtendedEffects,
    /// The frames, from the function to the call.
    pub frames: Vec<String>,
    /// The source location of each frame (see `ExprReportEntry::witness_locations`).
    pub locations: Vec<Option<String>>,
    /// Only cold paths reach the call.
    pub cold: bool,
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
    /// [`FunctionEffects::is_allocation_free`] decided it: it has no condition either.
    #[must_use]
    pub const fn is_allocation_free(&self, ignore_cold: bool) -> bool {
        self.allocation_free || (ignore_cold && self.hot_allocation_free)
    }

    /// Returns true if the function neither allocates nor reallocates and has no unknown effect
    /// under `ignore_cold` when its conditions do not: allocation-free under its conditions.
    #[must_use]
    pub const fn is_allocation_free_if_conditions(&self, ignore_cold: bool) -> bool {
        self.checked_effects(ignore_cold)
            .is_alloc_and_realloc_free()
    }

    /// The conditions that an allocation-free check under `ignore_cold` reads: those outside
    /// cold paths under `ignore_cold`, else all.
    pub fn checked_conditions(
        &self,
        ignore_cold: bool,
    ) -> impl Iterator<Item = &ReportCondition> + Clone {
        self.conditions
            .iter()
            .filter(move |condition| !(ignore_cold && condition.cold))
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
    /// The monomorphic instances of other crates' generic functions with conditions that the
    /// crate analyzed.
    pub conditional_instances: &'a [NodeId],
}

/// The effects of a local function as its report entry and its allocation-free assertions see
/// them. An `async fn` item only builds its future; the coroutine body runs when the future is
/// polled, so the item holds the effects of the body too.
#[derive(Debug, Clone)]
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
    /// The shortest path to a call of each witnessed extended effect of the function, else of
    /// its coroutine body ([`FunctionSummary::extended_sites`]).
    pub extended_sites: Vec<&'a ExtendedSite>,
    /// The conditions of the function and of its coroutine body, each with the node whose site
    /// it is.
    pub conditions: Vec<(NodeId, ConditionSite)>,
    /// The trait contracts that the effects of the coroutine body rest on; those of the
    /// function itself are in `summary`.
    pub body_contracts: &'a [ContractId],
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
            extended_sites: summary.extended_sites.iter().collect(),
            conditions: summary
                .conditions
                .iter()
                .map(|site| (node, *site))
                .collect(),
            body_contracts: &[],
        };
        if let Some((&body_node, body)) = async_bodies
            .get(&node)
            .and_then(|body_node| Some((body_node, result.summaries.get(body_node)?)))
        {
            // The body runs only if the future is polled.
            function.effects = function.effects.seq_conditional(body.effects);
            function.hot_effects = function.hot_effects.seq_conditional(body.hot_effects);
            function.extended_effects |= body.extended_effects;
            function.body_contracts = &body.contracts;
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
            for site in &body.extended_sites {
                if function
                    .extended_sites
                    .iter()
                    .all(|own| own.effect != site.effect)
                {
                    function.extended_sites.push(site);
                }
            }
            // The conditions of the body that the item does not have itself.
            for site in &body.conditions {
                if function
                    .conditions
                    .iter()
                    .all(|(_, own)| own.condition != site.condition)
                {
                    function.conditions.push((body_node, *site));
                }
            }
        }
        Some(function)
    }

    /// Returns true if the function satisfies an allocation-free check under `ignore_cold`: it
    /// neither allocates nor reallocates (a deallocation does not count), has no unknown effect,
    /// and has no condition (outside cold paths under `ignore_cold`).
    #[must_use]
    pub fn is_allocation_free(&self, ignore_cold: bool) -> bool {
        (self.effects.is_alloc_and_realloc_free() && self.conditions.is_empty())
            || (ignore_cold
                && self.hot_effects.is_alloc_and_realloc_free()
                && self.conditions.iter().all(|(_, site)| site.cold))
    }

    /// Returns true if the function neither allocates nor reallocates and has no unknown effect
    /// under `ignore_cold` when its conditions do not: allocation-free under its conditions.
    #[must_use]
    pub const fn is_allocation_free_if_conditions(&self, ignore_cold: bool) -> bool {
        self.checked_effects(ignore_cold)
            .is_alloc_and_realloc_free()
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
    /// The monomorphic instances of generic functions of other crates of the workspace that the
    /// crate analyzed, of those whose polymorphic body has conditions (see
    /// `FunctionReportEntry::generic_item`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instances: Vec<FunctionReportEntry>,
    /// The expression-level diagnostics.
    pub diagnostics: Vec<ExprReportEntry>,
    /// How often each rule of `--assume-alloc-free`, `--custom-allocator` and `--contract` of the
    /// run matched in this crate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_matches: Vec<RuleMatches>,
    /// The impls of trait methods with a contract that break it: those that the crate analyzed,
    /// and those of the dependencies whose summaries it read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract_violations: Vec<ContractViolation>,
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
    /// `--contract`: the `dyn` calls that take the contract and the impls that the analysis
    /// checks against it.
    Contract,
}

impl RuleFlag {
    /// The command-line option of the rule.
    #[must_use]
    pub const fn option(self) -> &'static str {
        match self {
            Self::AssumeAllocFree => "--assume-alloc-free",
            Self::Allocator => "--custom-allocator",
            Self::OpenTrait => "--open-trait",
            Self::Contract => "--contract",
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
    /// `nodes.conditional_instances` of other crates' functions, marking those of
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
            conditional_instances,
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
        // The local generic functions whose polymorphic bodies have conditions, which their
        // instances settle.
        let conditional_bodies: rustc_hash::FxHashSet<ItemId> = local()
            .filter(|(node, function)| node.is_polymorphic && !function.conditions.is_empty())
            .filter_map(|(node, _)| node.item)
            .collect();
        let entries = Entries {
            graph,
            result,
            names,
            keys,
        };
        let functions: Vec<FunctionReportEntry> = local()
            .map(|(node, function)| {
                let generic = node.is_generic
                    && node
                        .item
                        .is_some_and(|item| conditional_bodies.contains(&item));
                let asserted = asserted_alloc_free_nodes.contains(&node.id);
                entries.function(node, &function, asserted, generic)
            })
            .collect();
        let instances: Vec<FunctionReportEntry> = conditional_instances
            .iter()
            .filter_map(|&id| {
                let node = graph.node(id);
                let function = FunctionEffects::of(result, id, async_bodies)?;
                Some(entries.function(node, &function, false, true))
            })
            .collect();

        debug_assert!(
            has_unique_keys(&functions) && has_unique_keys(&instances),
            "a function has two entries in the report of `{}`",
            id.crate_name
        );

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
            contract_violations: Vec::new(),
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
    graph: &'a CallGraph,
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
            ..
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
        let extended_witnesses = function
            .extended_sites
            .iter()
            .map(|site| {
                let (frames, locations) =
                    witness_entries(result.witnesses.get(site.witness), names);
                ExtendedWitness {
                    effect: site.effect,
                    frames,
                    locations,
                    cold: site.cold,
                }
            })
            .collect();
        let mut key = names.name(node.name).as_ref().to_owned();
        if let Some(suffix) = keys.key_suffix(node.id) {
            key.push_str(&suffix);
        }
        FunctionReportEntry {
            key,
            conditions_not_recorded: false,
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
            extended_witnesses,
            conditions: self.conditions(&function.conditions),
            contracts: self.contracts(function),
            generic_item: if generic { node.item } else { None },
        }
    }

    /// The contracts that the effects of `function` and of its coroutine body rest on, each once.
    fn contracts(&self, function: &FunctionEffects<'_>) -> Vec<Contract> {
        let mut contracts = Vec::new();
        for &id in function
            .summary
            .contracts
            .iter()
            .chain(function.body_contracts)
        {
            let contract = self.graph.contracts.get(id);
            if !contracts.contains(contract) {
                contracts.push(contract.clone());
            }
        }
        contracts
    }

    /// The report entries of the conditions `sites`, each a site of its node: hot before cold,
    /// trait methods before drops, fewer call edges first, then by text.
    fn conditions(&self, sites: &[(NodeId, ConditionSite)]) -> Vec<ReportCondition> {
        let Self {
            graph,
            result,
            names,
            ..
        } = *self;
        let mut conditions: Vec<(bool, bool, u32, ReportCondition)> = sites
            .iter()
            .map(|(node, site)| {
                let condition = graph.conditions.get(site.condition);
                let (witness, locations) =
                    frame_entries(&result.condition_witness(graph, *node, site), names);
                (
                    site.cold,
                    condition.kind == ConditionKind::Drop,
                    site.call_edges,
                    ReportCondition {
                        text: names.name(condition.name).as_ref().to_owned(),
                        trait_method: condition
                            .trait_method
                            .map(|name| names.name(name).as_ref().to_owned()),
                        on: names.name(condition.on).as_ref().to_owned(),
                        witness,
                        locations,
                        cold: site.cold,
                    },
                )
            })
            .collect();
        conditions.sort_by(|a, b| (a.0, a.1, a.2, &a.3.text).cmp(&(b.0, b.1, b.2, &b.3.text)));
        conditions
            .into_iter()
            .map(|(_, _, _, condition)| condition)
            .collect()
    }
}

/// No two of `entries` share a key: the report lists each function once.
fn has_unique_keys(entries: &[FunctionReportEntry]) -> bool {
    let mut keys: Vec<&str> = entries.iter().map(|entry| entry.key.as_str()).collect();
    keys.sort_unstable();
    keys.windows(2).all(|pair| pair[0] != pair[1])
}

/// The frame names of a witness and the location of each, `file:line:col`.
pub(crate) fn witness_entries(
    witness: &heapguard_analysis::Witness,
    names: &NameRenderer<'_>,
) -> (Vec<String>, Vec<Option<String>>) {
    frame_entries(&witness.frames, names)
}

/// The names of `frames` and the location of each, `file:line:col`.
fn frame_entries(
    frames: &[WitnessFrame],
    names: &NameRenderer<'_>,
) -> (Vec<String>, Vec<Option<String>>) {
    frames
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

    /// The monomorphic instances that the workspace analyzed of `body`, a generic function with
    /// conditions: those of its own crate and those that other crates list, each with the crate
    /// whose report holds it. Empty for a function without conditions. Another polymorphic
    /// entry of the function, which has conditions of its own, is left out.
    #[must_use]
    pub fn instances_of(
        &self,
        body: &FunctionReportEntry,
    ) -> Vec<(&CrateReport, &FunctionReportEntry)> {
        let Some(item) = body.generic_item.filter(|_| !body.conditions.is_empty()) else {
            return Vec::new();
        };
        self.crates
            .iter()
            .flat_map(|c| c.functions.iter().chain(&c.instances).map(move |f| (c, f)))
            .filter(|(_, f)| f.generic_item == Some(item) && f.conditions.is_empty())
            .collect()
    }
}

json::json_file_methods!(CrateReport, WorkspaceReport);
