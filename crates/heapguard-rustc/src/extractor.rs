//! The MIR walk of a crate: the call graph of its functions and of the instances that they
//! reach, and the solve of their allocation effects.
//!
//! [`MirExtractor`] registers each function instance as a node ([`register_instance`]) whose
//! effects come from a rule that needs no body ([`callee`]: a model, a cached summary or an
//! assumption), or from its body ([`body`]); [`resolve`] finds the callee of each call, and
//! [`chain`] bounds the walk of a polymorphic recursion.
//!
//! [`register_instance`]: MirExtractor::register_instance

mod body;
mod callee;
mod chain;
mod conditions;
mod contracts;
mod drops;
mod facts;
mod formatting;
mod in_place;
mod resolve;
mod runtime_checks;
mod shims;
mod site_panics;

use crate::assume::AssumeRules;
use crate::cha::{collect_local_trait_impl_summaries, discover_inherited_default_methods};
use crate::cold::mark_cold_only_closures;
use crate::identity::ids::{self, item_id};
use crate::identity::{
    CanonicalPrinter, CrateNames, NameSource, NameTable, PathResolver, PrintedNames,
};
use crate::indirect::{
    CrateIndirectIndex, ParamSpec, SpecContext, format_spec_suffix, placeholder_argument,
};
use crate::models::{ModelIndex, UserAllocators};
use crate::rustc_util::{
    instantiate_ty, is_analyzable_body_owner, is_definition_up_to_regions, polymorphic_instance,
};
use crate::summaries::{CrateSummaries, SummarySources};
use callee::{Bodyless, Summaries};
use chain::CallChain;
pub use contracts::ContractBreach;
use contracts::Contracts;
use facts::has_alloc_free_marker;
pub(crate) use facts::safe_layout_of;
use heapguard_analysis::{
    AnalysisResult, CallGraph, CompilerNames, Contract, ContractId, ContractTable,
    DEFAULT_MAX_CONDITIONS, EdgeId, FrameName, InstanceId, ItemId, LocalEffectFact, NameId,
    NameRenderer, NameText, NodeId, SolverConfig, WitnessFrame, has_crate_marks, solve,
    write_resolved_marks,
};
use heapguard_models::{
    AbstractPredicate, AbstractSize, AllocationKind, CallTypeContext, CollectionOp, CompanionKind,
    EffectSummary, ExtendedEffects, MAX_COMPANIONS, ModelLookup,
};
use heapguard_report::{
    CachedCondition, CachedFunctionSummary, ContractViolation, DEFAULT_MAX_FN_TARGETS,
    DEFAULT_MAX_SPECIALIZATIONS, ReportKeys, RuleMatches, TraitImplSummary, UnresolvedTraitMethod,
    WorkspaceChaIndex,
};
use in_place::InPlaceItems;
use runtime_checks::body_check_may_fail;
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{DefId, LOCAL_CRATE, LocalDefId};
use rustc_hir::{CoroutineKind, CoroutineSource};
use rustc_middle::ty::{
    Instance, InstanceKind, ParamEnv, TyCtxt, TyKind, TypeVisitableExt, TypingEnv,
};
use rustc_span::Span;
use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::rc::Rc;

/// Configuration for the rustc MIR extractor & analyzer.
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent options of one analysis, each set by a different option of the run"
)]
pub struct ExtractorConfig {
    /// The most times that one function may recur on a call chain with larger generic arguments
    /// than each time before (a polymorphic recursion): the walk enters no instance past it.
    pub max_recursion: usize,
    /// The number of functions that one value may point to: a call through a function pointer
    /// that may reach more stays unresolved.
    pub max_fn_targets: usize,
    /// The most conditions of one generic function: a function with more is unknown.
    pub max_conditions: usize,
    /// The most 1-CFA specializations of one function for the values that its callers pass: a
    /// call past it walks the function without them.
    pub max_specializations: usize,
    /// Count the calls that run only while unwinding.
    pub include_unwind_paths: bool,
    /// Count heap-owning drop glue.
    pub include_drops: bool,
    /// The paths of the user's allocator functions.
    pub custom_allocators: Vec<String>,
    /// The rules of `--assume-alloc-free`: functions, instances and call sites that the user
    /// trusts not to allocate.
    pub assume_alloc_free: Vec<String>,
    /// The trait contracts of the run, in the order that the [`ContractId`]s of each graph
    /// number them first.
    pub contracts: Vec<Contract>,
    /// Where the summaries of other crates are.
    pub summaries: SummarySources,
    /// The crate is a dependency of the workspace, analyzed for its summaries alone: the walk
    /// leaves out the inherited default methods that only the index of `--closed-world` reads,
    /// the models and rules that name its items describe them, as they do for the crates that
    /// call them, and its `#[cold]` functions and `cold_path()` hints mark no cold paths.
    pub dependency: bool,
    /// The run writes the summaries of the crate for crates that read them without its MIR
    /// (`--mode cached`): the walk also analyzes each function whose arguments hold function
    /// pointers with the calls through them as conditions, which the callers in other crates
    /// settle with the functions that they pass
    /// ([`FunctionNode::argument_node`](heapguard_analysis::FunctionNode::argument_node)).
    pub exports_summaries: bool,
    /// The workspace index of trait implementations of `--closed-world`.
    pub cha_index: Option<WorkspaceChaIndex>,
}

impl Default for ExtractorConfig {
    fn default() -> Self {
        Self {
            max_recursion: heapguard_report::DEFAULT_MAX_RECURSION,
            max_fn_targets: DEFAULT_MAX_FN_TARGETS,
            max_conditions: DEFAULT_MAX_CONDITIONS,
            max_specializations: DEFAULT_MAX_SPECIALIZATIONS,
            include_unwind_paths: false,
            include_drops: true,
            custom_allocators: Vec::new(),
            assume_alloc_free: Vec::new(),
            contracts: Vec::new(),
            summaries: SummarySources::default(),
            dependency: false,
            exports_summaries: false,
            cha_index: None,
        }
    }
}

/// Complete crate-level analysis bundle produced by `heapguard-rustc` and consumed by `heapguard-lint`.
/// Its names render through [`CrateAnalysis::renderer`].
pub struct CrateAnalysis<'tcx> {
    tcx: TyCtxt<'tcx>,
    /// The call graph of the local functions and the instances that they reach.
    pub graph: CallGraph,
    /// The solved effects of the graph.
    pub result: AnalysisResult,
    /// Maps each call edge in the graph back to its projected rustc `Span` (for diagnostics).
    pub edge_spans: FxHashMap<EdgeId, Span>,
    /// Maps each call edge to the `LocalDefId` of the enclosing local function.
    pub edge_owners: FxHashMap<EdgeId, LocalDefId>,
    /// Maps each local `LocalDefId` to its root `NodeId` in the call graph.
    pub local_nodes: FxHashMap<LocalDefId, NodeId>,
    /// The node of the coroutine body (`name::{closure#0}`) of each local `async fn` or `gen fn`
    /// item and of each instance of one, by the node of the item or instance: the item only
    /// builds the future that runs the body.
    pub async_bodies: FxHashMap<NodeId, NodeId>,
    /// True for local nodes whose item definition originates from a `#[derive(...)]` macro.
    pub derive_owners: FxHashSet<LocalDefId>,
    /// Local functions annotated in-source with `#[doc(alias = "heapguard::alloc_free")]`
    /// or `/// @heapguard:alloc_free`.
    pub alloc_free_owners: FxHashSet<LocalDefId>,
    /// The trait methods of the `dyn Trait` and type-parameter calls that this crate leaves
    /// unresolved, sorted.
    pub unresolved_virtual_methods: Vec<UnresolvedTraitMethod>,
    /// The analyzed monomorphic instances of generic functions of other crates whose polymorphic
    /// body has conditions, as their summary caches record it: the report lists them, and
    /// `--assert-alloc-free` checks each of them with such a body.
    pub conditional_instances: Vec<NodeId>,
    /// The printer of the compiler names.
    printer: CanonicalPrinter<'tcx>,
    /// What each compiler name of the graph prints.
    name_table: NameTable<'tcx>,
    /// The default methods that the local impls inherit: the trait method, the impl and the node.
    inherited_default_nodes: Vec<(DefId, DefId, NodeId)>,
    /// The 1-CFA specialization of each node that a report may list and that is one.
    report_specs: FxHashMap<NodeId, SpecContext<'tcx>>,
    /// The matches of the rules of `--assume-alloc-free` and `--custom-allocator` in the analysis
    /// of the crate and in those that the summaries it read rest on, by the stable crate id of each
    /// analyzed crate: what the summaries of the crate as a dependency carry.
    pub rule_matches_by_crate: BTreeMap<u64, Vec<RuleMatches>>,
    /// How often each rule of `--assume-alloc-free`, `--custom-allocator` and `--contract`
    /// matched in the crate and in the analyses that the summaries it read rest on, each analyzed
    /// crate once.
    pub rule_matches: Vec<RuleMatches>,
    /// The nodes of the impl methods of contracted trait methods that the analysis checks, with
    /// the contract and the method of each ([`CrateAnalysis::contract_violations`]).
    contract_impls: Vec<(NodeId, ContractId, DefId)>,
    /// The impls of trait methods with a contract that break it in the analyses that the
    /// summaries that the crate read rest on, by the stable crate id of each analyzed crate.
    pub dependency_contract_violations: BTreeMap<u64, Vec<ContractViolation>>,
}

impl fmt::Debug for CrateAnalysis<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CrateAnalysis")
            .field("graph", &self.graph)
            .field("result", &self.result)
            .field("local_nodes", &self.local_nodes)
            .field(
                "unresolved_virtual_methods",
                &self.unresolved_virtual_methods,
            )
            .field("conditional_instances", &self.conditional_instances)
            .finish_non_exhaustive()
    }
}

impl CrateAnalysis<'_> {
    /// The renderer of the names of the graph and its witnesses, which reports, caches and
    /// diagnostics read.
    #[must_use]
    pub fn renderer(&self) -> NameRenderer<'_> {
        NameRenderer::new(&self.graph.names, self)
    }

    /// The local impl methods of traits that `--closed-world` exports, with their summaries, by
    /// the trait method; `names` renders their names.
    #[must_use]
    pub fn local_trait_impls(
        &self,
        names: &NameRenderer<'_>,
    ) -> BTreeMap<ItemId, Vec<TraitImplSummary>> {
        collect_local_trait_impl_summaries(
            self.tcx,
            &self.local_nodes,
            &self.inherited_default_nodes,
            &self.graph,
            &self.result,
            names,
            &self.printer,
        )
    }
}

impl CompilerNames for CrateAnalysis<'_> {
    fn write_name(&self, index: u32, out: &mut String) {
        PrintedNames::new(&self.name_table, &self.printer).write_name(index, out);
    }

    fn resolve_marks(&self, text: &str) -> Option<String> {
        has_crate_marks(text).then(|| {
            let mut out = String::with_capacity(text.len());
            write_resolved_marks(text, &mut out, |crate_mark, out| {
                self.printer.crates().write_mark_label(crate_mark, out)
            });
            out
        })
    }
}

/// The names of a crate analysis as the summaries that other crates read show them
/// ([`CrateAnalysis::exported_names`]): every path as another crate sees it, crate labels as the
/// marks of their crates, and the frames of other crates' summaries as they came.
pub struct ExportedNames<'a, 'tcx> {
    analysis: &'a CrateAnalysis<'tcx>,
}

impl fmt::Debug for ExportedNames<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportedNames").finish_non_exhaustive()
    }
}

impl CompilerNames for ExportedNames<'_, '_> {
    fn write_name(&self, index: u32, out: &mut String) {
        let analysis = self.analysis;
        analysis.printer.exporting(|| {
            PrintedNames::new(&analysis.name_table, &analysis.printer).write_name(index, out);
        });
    }
}

impl ReportKeys for CrateAnalysis<'_> {
    fn key_suffix(&self, node: NodeId) -> Option<String> {
        let spec = self.report_specs.get(&node)?;
        Some(format_spec_suffix(&self.printer, spec))
    }
}

impl<'tcx> CrateAnalysis<'tcx> {
    /// The names of the analysis as the summaries that other crates read show them: render a
    /// summary cache through a [`NameRenderer`] of these, the report and the diagnostics through
    /// [`Self::renderer`].
    #[must_use]
    pub fn exported_names(&self) -> ExportedNames<'_, 'tcx> {
        ExportedNames { analysis: self }
    }

    /// Run full demand-driven MIR extraction, abstract interpretation, and interprocedural
    /// SCC fixed-point solving across the entire local crate.
    #[must_use]
    pub fn analyze_crate(tcx: TyCtxt<'tcx>, config: &ExtractorConfig) -> Self {
        let crates = CrateNames::new(tcx);
        let resolver = PathResolver::new(tcx, &crates, config.dependency);
        let summaries = CrateSummaries::new(tcx, &config.summaries);
        let mut extractor = MirExtractor::new(tcx, config, &resolver, &summaries);
        extractor.discover_local_crate(config.dependency, config.exports_summaries);
        extractor.run_worklist();
        extractor.mark_unwalked_local_nodes();
        extractor.fold_unsettled_conditions();
        mark_cold_only_closures(tcx, &mut extractor.graph, &extractor.local_nodes);
        let solver_config = SolverConfig {
            include_unwind_paths: config.include_unwind_paths,
            include_drops: config.include_drops,
            max_conditions: config.max_conditions,
            ..SolverConfig::default()
        };
        let result = solve(&extractor.graph, &solver_config);
        let conditional_instances = extractor.conditional_instances();
        let mut unresolved_virtual_methods: Vec<UnresolvedTraitMethod> = extractor
            .unresolved_virtual_methods
            .iter()
            .map(|&def_id| UnresolvedTraitMethod {
                method: item_id(tcx, def_id),
                path: extractor.trait_method_path(def_id),
            })
            .collect();
        unresolved_virtual_methods.sort();
        let own_matches: Vec<RuleMatches> = extractor
            .assume
            .match_counts()
            .chain(extractor.allocators.match_counts())
            .chain(extractor.contracts.match_counts())
            .collect();
        let mut rule_matches = own_matches.clone();
        let mut rule_matches_by_crate: BTreeMap<u64, Vec<RuleMatches>> = BTreeMap::new();
        for (crate_id, dependency) in summaries.dependency_rule_matches() {
            for matched in dependency {
                if let Some(own) = rule_matches
                    .iter_mut()
                    .find(|own| own.flag == matched.flag && own.rule == matched.rule)
                {
                    own.matches += matched.matches;
                }
            }
            rule_matches_by_crate.insert(crate_id, dependency.to_vec());
        }
        if !own_matches.is_empty() {
            rule_matches_by_crate.insert(tcx.stable_crate_id(LOCAL_CRATE).as_u64(), own_matches);
        }
        let dependency_contract_violations = summaries
            .dependency_contract_violations()
            .into_iter()
            .map(|(crate_id, violations)| (crate_id, violations.to_vec()))
            .collect();

        Self {
            tcx,
            graph: extractor.graph,
            result,
            edge_spans: extractor.edge_spans,
            edge_owners: extractor.edge_owners,
            local_nodes: extractor.local_nodes,
            async_bodies: extractor.async_bodies,
            derive_owners: extractor.derive_owners,
            alloc_free_owners: extractor.alloc_free_owners,
            unresolved_virtual_methods,
            conditional_instances,
            printer: extractor.printer,
            name_table: extractor.name_table,
            inherited_default_nodes: extractor.inherited_default_nodes,
            report_specs: extractor.report_specs,
            rule_matches,
            rule_matches_by_crate,
            contract_impls: extractor.contract_impls,
            dependency_contract_violations,
        }
    }
}

/// A function instance that waits for the walk of its body.
struct WorkItem<'tcx> {
    node_id: NodeId,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    /// The call chain on which the walk first reached the instance.
    chain: Rc<CallChain<'tcx>>,
    spec_ctx: SpecContext<'tcx>,
    spec_depth: usize,
}

/// The modeled collection operation of a modeled `CallGraph` node and the companion calls of its
/// model, so a call of the node never repeats the lookup of its model or the facts of its call.
#[derive(Debug, Clone)]
pub(super) struct ModeledCallMeta {
    pub(super) op: CollectionOp,
    pub(super) elem_size: AbstractSize,
    pub(super) companions: [CompanionKind; MAX_COMPANIONS],
}

/// The state of the walk of one crate.
struct MirExtractor<'cfg, 'tcx> {
    tcx: TyCtxt<'tcx>,
    /// The printer of the compiler names, which the walk asks only for the few names that it
    /// compares or that a rule of the user matches.
    printer: CanonicalPrinter<'tcx>,
    /// What each compiler name of the graph prints.
    name_table: NameTable<'tcx>,
    /// The specs of the models, resolved on demand.
    models: ModelIndex<'cfg, 'tcx>,
    /// The functions that the user names as allocators.
    allocators: UserAllocators,
    /// The functions, instances and call sites that the user trusts not to allocate.
    assume: AssumeRules,
    /// The trait contracts of the run.
    contracts: Contracts,
    /// The nodes of the impl methods of contracted trait methods, with the contract and the
    /// method of each ([`CrateAnalysis::contract_violations`]).
    contract_impls: Vec<(NodeId, ContractId, DefId)>,
    /// The summaries of other crates, by the crate and the node of each function: an instance by
    /// its own id, a function by its polymorphic body ([`InstanceId::of_item`]). A summary
    /// stands only for a function of its own crate, not for one at the same path in another
    /// crate of the same name.
    summaries: &'cfg CrateSummaries<'tcx>,
    /// The instances of generic functions that the walk entered or that a summary describes,
    /// when there are summaries of the workspace: those whose polymorphic summary has conditions
    /// are [`MirExtractor::conditional_instances`].
    generic_instances: Vec<NodeId>,
    cha_index: Option<&'cfg WorkspaceChaIndex>,
    max_recursion: usize,
    /// The most 1-CFA specializations of one node ([`ExtractorConfig::max_specializations`]).
    max_specializations: usize,
    include_drops: bool,
    /// The local crate is a crate of the workspace, not a dependency analyzed for its summaries
    /// ([`ExtractorConfig::dependency`]): its cold hints mark cold paths
    /// ([`MirExtractor::honors_cold_hints`]).
    local_in_workspace: bool,
    graph: CallGraph,
    /// Fast lookup from an unspecialized `Instance` and the environment of its caller (empty for
    /// a monomorphic one) to its `NodeId` (avoids hashing ids on repeated calls).
    instance_nodes: FxHashMap<(Instance<'tcx>, ParamEnv<'tcx>), NodeId>,
    /// The nodes of the summaries of other crates with conditions that wait for the walk to
    /// settle them with the arguments of their instance, with the conditions of their file
    /// ([`MirExtractor::settle_conditions`]).
    pending_settles: FxHashMap<NodeId, (&'cfg CachedFunctionSummary, &'cfg [CachedCondition])>,
    modeled_meta: FxHashMap<NodeId, ModeledCallMeta>,
    visited: FxHashSet<NodeId>,
    worklist: VecDeque<WorkItem<'tcx>>,
    /// The 1-CFA specializations of each node, by the node without them and whether they hold
    /// the type parameters or argument placeholders of their callers: those of the generic
    /// callers do not take the places of the monomorphic ones.
    spec_counts: FxHashMap<(InstanceId, bool), usize>,
    edge_spans: FxHashMap<EdgeId, Span>,
    edge_owners: FxHashMap<EdgeId, LocalDefId>,
    local_nodes: FxHashMap<LocalDefId, NodeId>,
    async_bodies: FxHashMap<NodeId, NodeId>,
    /// The coroutine body of each local `async fn` or `gen fn` item, by the item.
    fn_bodies: FxHashMap<LocalDefId, LocalDefId>,
    /// The default methods that the local impls inherit: the trait method, the impl and the node.
    inherited_default_nodes: Vec<(DefId, DefId, NodeId)>,
    /// The 1-CFA specialization of each node that a report may list and that is one: an instance
    /// of a generic function of another crate.
    report_specs: FxHashMap<NodeId, SpecContext<'tcx>>,
    /// The trait methods of the `dyn Trait` and type-parameter calls that stay unresolved.
    unresolved_virtual_methods: FxHashSet<DefId>,
    derive_owners: FxHashSet<LocalDefId>,
    alloc_free_owners: FxHashSet<LocalDefId>,
    indirect_index: CrateIndirectIndex<'tcx>,
    /// The items of the in-place collect of the standard library, found at the first `collect`.
    in_place_items: OnceCell<Option<InPlaceItems>>,
    /// Whether the body of a pure function has a runtime check that may fail, by its item.
    pure_checks: FxHashMap<DefId, bool>,
}

impl<'cfg, 'tcx> MirExtractor<'cfg, 'tcx> {
    fn new(
        tcx: TyCtxt<'tcx>,
        config: &'cfg ExtractorConfig,
        resolver: &'cfg PathResolver<'cfg, 'tcx>,
        summaries: &'cfg CrateSummaries<'tcx>,
    ) -> Self {
        Self {
            tcx,
            models: ModelIndex::new(tcx, resolver),
            allocators: UserAllocators::new(&config.custom_allocators),
            printer: CanonicalPrinter::new(tcx),
            name_table: NameTable::default(),
            assume: AssumeRules::new(config.assume_alloc_free.iter().map(String::as_str)),
            contracts: Contracts::new(&config.contracts),
            contract_impls: Vec::new(),
            summaries,
            generic_instances: Vec::new(),
            cha_index: config.cha_index.as_ref(),
            max_recursion: config.max_recursion,
            max_specializations: config.max_specializations,
            include_drops: config.include_drops,
            local_in_workspace: !config.dependency,
            graph: CallGraph::with_contracts(ContractTable::new(config.contracts.clone())),
            instance_nodes: FxHashMap::default(),
            pending_settles: FxHashMap::default(),
            modeled_meta: FxHashMap::default(),
            visited: FxHashSet::default(),
            worklist: VecDeque::new(),
            spec_counts: FxHashMap::default(),
            edge_spans: FxHashMap::default(),
            edge_owners: FxHashMap::default(),
            local_nodes: FxHashMap::default(),
            async_bodies: FxHashMap::default(),
            fn_bodies: FxHashMap::default(),
            inherited_default_nodes: Vec::new(),
            report_specs: FxHashMap::default(),
            unresolved_virtual_methods: FxHashSet::default(),
            derive_owners: FxHashSet::default(),
            alloc_free_owners: FxHashSet::default(),
            indirect_index: CrateIndirectIndex::build(tcx, config.max_fn_targets),
            in_place_items: OnceCell::new(),
            pure_checks: FxHashMap::default(),
        }
    }

    /// Registers the local functions and walks them, with the inherited default methods of the
    /// local impls unless the crate is a `dependency`.
    fn discover_local_crate(&mut self, dependency: bool, exports_summaries: bool) {
        for local_def_id in self.tcx.hir_body_owners() {
            let def_id = local_def_id.to_def_id();
            if !is_analyzable_body_owner(self.tcx, def_id) {
                continue;
            }

            if crate::span::is_from_derive_macro(self.tcx.def_span(def_id)) {
                self.derive_owners.insert(local_def_id);
            }
            if has_alloc_free_marker(self.tcx, def_id) {
                self.alloc_free_owners.insert(local_def_id);
            }

            let (instance, typing_env) = polymorphic_instance(self.tcx, def_id);
            let node_id = self.register_instance(instance, typing_env, true, None);
            self.local_nodes.insert(local_def_id, node_id);
            self.enqueue(
                node_id,
                instance,
                typing_env,
                CallChain::root(instance),
                SpecContext::new(),
                0,
            );
            // Other crates call only the functions that they reach.
            if exports_summaries
                && matches!(self.tcx.def_kind(def_id), DefKind::Fn | DefKind::AssocFn)
                && self
                    .tcx
                    .effective_visibilities(())
                    .is_reachable(local_def_id)
            {
                self.register_argument_node(node_id, instance, typing_env);
            }
        }
        for (&body, &body_node) in &self.local_nodes {
            if self.tcx.def_kind(body) == DefKind::Closure
                && let Some(CoroutineKind::Desugared(_, CoroutineSource::Fn)) =
                    self.tcx.coroutine_kind(body)
            {
                let item = self.tcx.local_parent(body);
                if let Some(&item_node) = self.local_nodes.get(&item) {
                    self.async_bodies.insert(item_node, body_node);
                    self.fn_bodies.insert(item, body);
                }
            }
        }

        if dependency {
            return;
        }
        // Also analyze the trait default methods that the local impls inherit, so the
        // `--closed-world` workspace CHA sees them alongside overridden methods.
        for (trait_method, impl_def_id, inst, env) in discover_inherited_default_methods(self.tcx) {
            let node_id = self.register_instance(inst, env, false, None);
            self.inherited_default_nodes
                .push((trait_method, impl_def_id, node_id));
            if !self.graph.node(node_id).is_model_derived
                || self.pending_settles.contains_key(&node_id)
            {
                self.enqueue(
                    node_id,
                    inst,
                    env,
                    CallChain::root(inst),
                    SpecContext::new(),
                    0,
                );
            }
        }
    }

    /// The canonical path of `def_id` without arguments, printed now: for the few items that a
    /// rule of the user matches.
    fn item_path(&self, def_id: DefId) -> String {
        let mut path = String::new();
        self.printer.write_item(def_id, &mut path);
        path
    }

    /// The path of the trait method `def_id` that the patterns of `--open-trait` match: its
    /// canonical path, after the name of the analyzed crate for one of its own traits, as the
    /// other crates of the workspace name it (`codec_traits::PureCodec::encode`).
    fn trait_method_path(&self, def_id: DefId) -> String {
        let path = self.item_path(def_id);
        if def_id.is_local() {
            format!("{}::{path}", self.tcx.crate_name(LOCAL_CRATE))
        } else {
            path
        }
    }

    /// The name of `source` in the graph.
    fn intern(&mut self, source: NameSource<'tcx>) -> NameId {
        self.name_table.intern(&mut self.graph.names, source)
    }

    /// What the compiler name `id` prints; none for a static or owned text.
    fn name_source(&self, id: NameId) -> Option<NameSource<'tcx>> {
        match *self.graph.names.text(id) {
            NameText::Compiler(index) => Some(self.name_table.source(index)),
            NameText::Static(_) | NameText::Owned(_) => None,
        }
    }

    /// The text of the name `id`, rendered now: for the few names that the walk compares or that
    /// a rule of the user matches.
    fn name_text(&self, id: NameId) -> Rc<str> {
        match self.graph.names.text(id) {
            NameText::Static(text) => Rc::from(*text),
            NameText::Owned(text) => Rc::clone(text),
            &NameText::Compiler(index) => {
                let mut out = String::new();
                PrintedNames::new(&self.name_table, &self.printer).write_name(index, &mut out);
                Rc::from(out)
            }
        }
    }

    /// Gives each local node that the walk registered but never entered unknown effects
    /// (`polymorphic recursion limit reached`): an instance that calls reached only past the
    /// recursion limit, whose body nobody read. Its entry is a function of the report, so it must
    /// not claim to have no effects (kyle-elliott/heapguard#49); its callers are unknown through
    /// the call already. Walking such an instance instead could go on without end
    /// ([`chain`]).
    fn mark_unwalked_local_nodes(&mut self) {
        let unwalked: Vec<NodeId> = self
            .graph
            .nodes()
            .iter()
            .filter(|node| {
                node.is_local && !node.is_model_derived && !self.visited.contains(&node.id)
            })
            .map(|node| node.id)
            .collect();
        for node_id in unwalked {
            let node = self.graph.node_mut(node_id);
            node.local_effects = EffectSummary::unknown();
            node.local_fact = Some(LocalEffectFact {
                kind: AllocationKind::Unknown,
                size: AbstractSize::Unknown,
                predicate: AbstractPredicate::RecursionLimit,
                head_span: None,
                witness_tail: Vec::new(),
            });
        }
    }

    fn run_worklist(&mut self) {
        while let Some(item) = self.worklist.pop_front() {
            if !self.visited.insert(item.node_id) {
                continue;
            }
            self.analyze_instance(&item);
        }
    }

    fn enqueue(
        &mut self,
        node_id: NodeId,
        instance: Instance<'tcx>,
        typing_env: TypingEnv<'tcx>,
        chain: Rc<CallChain<'tcx>>,
        spec_ctx: SpecContext<'tcx>,
        spec_depth: usize,
    ) {
        if !self.visited.contains(&node_id) {
            self.worklist.push_back(WorkItem {
                node_id,
                instance,
                typing_env,
                chain,
                spec_ctx,
                spec_depth,
            });
        }
    }

    /// The frames of the model texts `tail` below the node `node_id`, without those at the start
    /// that repeat the name of the node: the witness shows that name once.
    fn model_tail(
        &mut self,
        node_id: NodeId,
        tail: impl IntoIterator<Item = Cow<'static, str>>,
    ) -> Vec<WitnessFrame> {
        let node_name = self.name_text(self.graph.node(node_id).name);
        tail.into_iter()
            .skip_while(|frame| frame.as_ref() == node_name.as_ref())
            .map(|frame| {
                let name = match frame {
                    Cow::Borrowed(text) => self.graph.names.intern_static(text),
                    Cow::Owned(text) => self.graph.names.intern_owned(&text),
                };
                WitnessFrame::named(FrameName::Fn(name))
            })
            .collect()
    }

    /// Applies a Layer 1/2 [`ModelLookup`] result to `node_id` and records [`ModeledCallMeta`]
    /// for semantic collection models. Shared by `register_instance` and `resolve_without_instance`.
    pub(super) fn apply_model_lookup(
        &mut self,
        node_id: NodeId,
        lookup: ModelLookup,
        type_ctx: &CallTypeContext,
    ) {
        match lookup {
            ModelLookup::Terminal(term) => {
                let witness_tail = self.model_tail(node_id, [term.canonical_name.clone()]);
                let node = self.graph.node_mut(node_id);
                node.is_model_derived = true;
                node.local_effects = term.effects;
                node.local_fact = Some(LocalEffectFact {
                    kind: term.allocation_kind(),
                    size: term.size,
                    predicate: term.predicate,
                    head_span: None,
                    witness_tail,
                });
            }
            ModelLookup::Semantic(sem) => {
                let op = sem.op;
                // The element size comes from the type of the call, not from the size of the
                // allocation of the model: the one of a free model (`Vec::new`) is zero.
                let elem_size = type_ctx.op_elem_size(op);
                let witness_tail = if sem.effects.is_allocation_free() {
                    Vec::new()
                } else {
                    self.model_tail(
                        node_id,
                        sem.witness_tail.iter().map(|&frame| Cow::Borrowed(frame)),
                    )
                };
                let node = self.graph.node_mut(node_id);
                node.is_model_derived = true;
                node.local_effects = sem.effects;
                node.local_extended |= sem.extended;
                if !sem.effects.is_allocation_free() {
                    node.local_fact = Some(LocalEffectFact {
                        kind: sem.allocation_kind(),
                        size: sem.size,
                        predicate: sem.predicate,
                        head_span: None,
                        witness_tail,
                    });
                }
                self.modeled_meta.insert(
                    node_id,
                    ModeledCallMeta {
                        op,
                        elem_size,
                        companions: sem.companions,
                    },
                );
            }
        }
    }

    /// The node of `instance` under `typing_env`, a local root when `is_local`, or of its 1-CFA
    /// specialization `spec` with its id. A polymorphic instance has a node for each environment
    /// of its callers (soundness: the walk of its body resolves what the bounds of the
    /// environment tell, `I::Item = u32`, so a caller with other bounds must not share it),
    /// except a constructor, which has no body: its node is that of its declared environment. An
    /// instance that stands for a local definition under its declared environment
    /// ([`MirExtractor::definition_node`]) shares its node; another polymorphic instance of a
    /// local definition, or one under the environment of a caller, gets a node that is no local
    /// root ([`MirExtractor::is_reported`]). A new node gets the effects of the rule that
    /// describes the instance without its body ([`MirExtractor::bodyless`]), else of a foreign
    /// function, else none yet: the walk enters its body.
    fn register_instance(
        &mut self,
        instance: Instance<'tcx>,
        typing_env: TypingEnv<'tcx>,
        is_local: bool,
        spec: Option<(InstanceId, &SpecContext<'tcx>)>,
    ) -> NodeId {
        let specialized = spec.is_some();
        let env = if !instance.args.has_non_region_param() {
            ParamEnv::empty()
        } else if matches!(self.tcx.def_kind(instance.def_id()), DefKind::Ctor(..)) {
            self.tcx.param_env(instance.def_id())
        } else {
            typing_env.param_env
        };
        let id = if let Some((id, _)) = spec {
            id
        } else if let Some(&existing) = self.instance_nodes.get(&(instance, env)) {
            return existing;
        } else if let Some(definition) = self.definition_node(instance, env) {
            self.instance_nodes.insert((instance, env), definition);
            return definition;
        } else {
            ids::with_env(self.tcx, instance, env)
        };
        if let Some(existing) = self.graph.node_of(id) {
            if !specialized {
                self.instance_nodes.insert((instance, env), existing);
            }
            return existing;
        }

        let callee = self.callee(instance, typing_env, id);
        let summaries = if is_local {
            Summaries::None
        } else {
            Summaries::Instance { specialized }
        };
        let rule = self.bodyless(&callee, summaries);
        let is_foreign = callee.is_foreign;
        let generic = callee.is_generic() && self.summaries.has_workspace_summaries();
        let walked_generic = generic && rule.is_none();
        let listed_generic =
            walked_generic || (generic && matches!(rule, Some(Bodyless::Cached(..))));
        // Never mark 1-CFA specialized clones or the instances of a generic caller as local roots
        // so `CrateReport.functions` counts each local function exactly once.
        let is_root = is_local && !specialized && self.is_reported(instance, env);
        let node_id = self.insert_callee_node(&callee, is_root);
        if !specialized {
            self.instance_nodes.insert((instance, env), node_id);
        }
        // The definition of a method or a monomorphic instance of one, not a polymorphic one of
        // a caller, whose conditions are the caller's.
        if is_root || (!specialized && !instance.args.has_non_region_param()) {
            self.note_contract_impl(node_id, instance);
        }
        // An instance under argument placeholders only serves the summary of their function.
        let placeholders = spec.is_some_and(|(_, spec)| {
            spec.iter().any(|(_, value)| {
                matches!(value, ParamSpec::ConstFns(fns)
                    if fns.iter().any(|&inst| placeholder_argument(self.tcx, inst).is_some()))
            })
        });
        if listed_generic && !placeholders {
            self.generic_instances.push(node_id);
        }
        if walked_generic
            && !placeholders
            && let Some((_, spec)) = spec
        {
            self.report_specs.insert(node_id, spec.clone());
        }
        // A pure function that the walk does not enter panics on the runtime checks of its body.
        if matches!(rule, Some(Bodyless::Free)) && !is_foreign {
            let tcx = self.tcx;
            let def_id = instance.def_id();
            if *self
                .pure_checks
                .entry(def_id)
                .or_insert_with(|| body_check_may_fail(tcx, def_id))
            {
                self.graph.node_mut(node_id).local_extended |= ExtendedEffects::PANIC;
            }
        }
        match rule {
            Some(rule) => self.apply_bodyless(node_id, rule),
            // An `extern "C"` function without a rule: unknown, as no body tells its effects.
            None if is_foreign => {
                let name = self.intern(NameSource::Item(instance.def_id()));
                let witness = WitnessFrame::named(FrameName::Foreign(name));
                let node = self.graph.node_mut(node_id);
                node.has_body = false;
                node.local_effects = EffectSummary::unknown();
                node.local_fact = Some(LocalEffectFact {
                    kind: AllocationKind::Unknown,
                    size: AbstractSize::Unknown,
                    predicate: AbstractPredicate::ForeignFunction,
                    head_span: None,
                    witness_tail: vec![witness],
                });
            }
            None => {}
        }
        node_id
    }

    /// Whether the report lists the unspecialized `instance` of a local function under the
    /// environment `env` of its node: its definition under its declared environment, which
    /// [`MirExtractor::discover_local_crate`] registers first (a constructor, which has no body
    /// to register, at its first call with the arguments of its definition), or a monomorphic
    /// instance. The report lists a definition once: its nodes under the environments of its
    /// callers serve their verdicts. Another polymorphic instance (`Crew::<'_, D>::home`, called
    /// from a generic `perform::<D>`) is the generic body under the environment of a generic
    /// caller: its entry would only repeat that of the definition, whose instances resolve both
    /// (kyle-elliott/heapguard#38), and its name that of another such instance whose type
    /// parameters print alike. Its node stays apart, so its callers keep what that environment
    /// tells about its type parameters.
    fn is_reported(&self, instance: Instance<'tcx>, env: ParamEnv<'tcx>) -> bool {
        !instance.args.has_non_region_param()
            || instance.def_id().as_local().is_none_or(|def_id| {
                !self.local_nodes.contains_key(&def_id)
                    && is_definition_up_to_regions(self.tcx, instance.def_id(), instance.args)
                    && env == self.tcx.param_env(def_id)
            })
    }

    /// The root node of the local definition that `instance` under the environment `env` of its
    /// caller stands for: an instance of a call whose arguments are those of the definition up to
    /// the regions that the call erases (`S::<'_>::copy` of `impl<'a> S<'a>`), from a caller
    /// whose environment is that of the definition (the definition itself, a recursion). The
    /// calls share the node of the definition, its entry, its diagnostics and the abstract
    /// interpretation of its body (kyle-elliott/heapguard#38).
    fn definition_node(&self, instance: Instance<'tcx>, env: ParamEnv<'tcx>) -> Option<NodeId> {
        let InstanceKind::Item(def_id) = instance.def else {
            return None;
        };
        let &node = self.local_nodes.get(&def_id.as_local()?)?;
        (is_definition_up_to_regions(self.tcx, def_id, instance.args)
            && env == self.tcx.param_env(def_id))
        .then_some(node)
    }

    /// Gives `item_node`, the node of `item` under `typing_env`, the node of its coroutine body
    /// in `async_bodies` when `item` is an instance of a local `async fn` or `gen fn` with a report
    /// entry of its own (`fetch::<u32>`), and walks that body below the call chain `item_chain`
    /// of the item at the specialization depth `spec_depth`: the entry holds the effects of the
    /// body, as that of the item does (kyle-elliott/heapguard#34). An instance of another crate's
    /// `async fn` needs none: the summary of the item only builds the future, so its instances
    /// are not listed.
    fn link_fn_body(
        &mut self,
        item_node: NodeId,
        item: Instance<'tcx>,
        typing_env: TypingEnv<'tcx>,
        item_chain: &Rc<CallChain<'tcx>>,
        spec_depth: usize,
    ) {
        if !self.graph.node(item_node).is_local || self.async_bodies.contains_key(&item_node) {
            return;
        }
        let InstanceKind::Item(def_id) = item.def else {
            return;
        };
        let Some(&body_def) = def_id
            .as_local()
            .and_then(|def_id| self.fn_bodies.get(&def_id))
        else {
            return;
        };
        // The type of the body is generic over the parameters of the item.
        let body_ty = self
            .tcx
            .type_of(body_def)
            .instantiate_identity()
            .skip_normalization();
        let Some(ty) = instantiate_ty(self.tcx, item, typing_env, body_ty) else {
            return;
        };
        let TyKind::Coroutine(body_def, body_args) = *ty.kind() else {
            return;
        };
        let body = Instance::new_raw(body_def, body_args);
        let body_node = self.register_instance(body, typing_env, true, None);
        self.async_bodies.insert(item_node, body_node);
        self.enqueue(
            body_node,
            body,
            typing_env,
            CallChain::call(item_chain, body),
            SpecContext::new(),
            spec_depth,
        );
    }
}
