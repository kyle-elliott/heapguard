//! The MIR walk of a crate: the call graph of its functions and of the instances that they
//! reach, and the solve of their allocation effects.
//!
//! [`MirExtractor`] registers each function instance as a node ([`register_instance`]) whose
//! effects come from a rule that needs no body ([`callee`]: a model, a cached summary or an
//! assumption), or from its body ([`body`]); [`resolve`] finds the callee of each call.
//!
//! [`register_instance`]: MirExtractor::register_instance

mod body;
mod callee;
mod drops;
mod facts;
mod in_place;
mod names;
mod resolve;

use crate::assume::AssumeRules;
use crate::cha::{collect_local_trait_impl_summaries, discover_inherited_default_methods};
use crate::cold::mark_cold_only_closures;
use crate::indirect::{CrateIndirectIndex, SpecContext};
use crate::rustc_util::{canonical_def_key, is_analyzable_body_owner, polymorphic_instance};
use callee::Summaries;
use facts::has_alloc_free_marker;
use heapguard_analysis::{
    AnalysisResult, CallGraph, EdgeId, IncompleteReason, LocalEffectFact, NodeId, SolverConfig,
    WitnessFrame, solve,
};
use heapguard_models::{
    AbstractPredicate, AbstractSize, AllocationKind, CallTypeContext, CollectionOp, CompanionKind,
    EffectSummary, ModelLookup, ModelRegistry,
};
use heapguard_report::{
    CachedFunctionSummary, CrateSummaryCache, DEFAULT_MAX_FN_TARGETS, TraitImplSummary,
    UnresolvedTraitMethod, WorkspaceChaIndex,
};
use in_place::InPlaceItems;
use names::{InstanceKey, Names};
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{DefId, LocalDefId};
use rustc_hir::{CoroutineKind, CoroutineSource};
use rustc_middle::ty::{Instance, List, Ty, TyCtxt, TypingEnv};
use rustc_span::Span;
use std::cell::OnceCell;
use std::collections::{BTreeMap, VecDeque};

/// Configuration for the rustc MIR extractor & analyzer.
#[derive(Debug, Clone)]
pub struct ExtractorConfig {
    /// The deepest call chain that the walk enters.
    pub max_call_depth: usize,
    /// The number of functions that one value may point to: a call through a function pointer
    /// that may reach more stays unresolved.
    pub max_fn_targets: usize,
    /// Count the calls that run only while unwinding.
    pub include_unwind_paths: bool,
    /// Count heap-owning drop glue.
    pub include_drops: bool,
    /// The paths of the user's allocator functions.
    pub custom_allocators: Vec<String>,
    /// The rules of `--assume-alloc-free`: functions, instances and call sites that the user
    /// trusts not to allocate.
    pub assume_alloc_free: Vec<String>,
    /// The summary caches of other crates.
    pub external_caches: Vec<CrateSummaryCache>,
    /// The workspace index of trait implementations of `--closed-world`.
    pub cha_index: Option<WorkspaceChaIndex>,
}

impl Default for ExtractorConfig {
    fn default() -> Self {
        Self {
            max_call_depth: heapguard_report::DEFAULT_MAX_CALL_DEPTH,
            max_fn_targets: DEFAULT_MAX_FN_TARGETS,
            include_unwind_paths: false,
            include_drops: true,
            custom_allocators: Vec::new(),
            assume_alloc_free: Vec::new(),
            external_caches: Vec::new(),
            cha_index: None,
        }
    }
}

/// Complete crate-level analysis bundle produced by `heapguard-rustc` and consumed by `heapguard-lint`.
#[derive(Debug)]
pub struct CrateAnalysis<'tcx> {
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
    /// item, by the node of the item: the item only builds the future that runs the body.
    pub async_bodies: FxHashMap<NodeId, NodeId>,
    /// True for local nodes whose item definition originates from a `#[derive(...)]` macro.
    pub derive_owners: FxHashSet<LocalDefId>,
    /// Local functions annotated in-source with `#[doc(alias = "heapguard::alloc_free")]`
    /// or `/// @heapguard:alloc_free`.
    pub alloc_free_owners: FxHashSet<LocalDefId>,
    /// Exported local trait-impl method summaries for `--closed-world` workspace CHA.
    pub local_trait_impls: BTreeMap<String, Vec<TraitImplSummary>>,
    /// The trait methods of the `dyn Trait` and type-parameter calls that this crate leaves
    /// unresolved, sorted.
    pub unresolved_virtual_methods: Vec<UnresolvedTraitMethod>,
    /// The analyzed instances of generic functions of other crates whose polymorphic body is
    /// incomplete only through its type parameters, as their summary caches record it: the
    /// report lists them, and `--assert-alloc-free` checks such a body through its instances.
    pub polymorphic_body_instances: Vec<NodeId>,
    _marker: std::marker::PhantomData<&'tcx ()>,
}

impl<'tcx> CrateAnalysis<'tcx> {
    /// Run full demand-driven MIR extraction, abstract interpretation, and interprocedural
    /// SCC fixed-point solving across the entire local crate.
    #[must_use]
    pub fn analyze_crate(tcx: TyCtxt<'tcx>, config: &ExtractorConfig) -> Self {
        let mut extractor = MirExtractor::new(tcx, config);
        extractor.discover_local_crate();
        extractor.run_worklist();
        mark_cold_only_closures(tcx, &mut extractor.graph, &extractor.local_nodes);
        let solver_config = SolverConfig {
            include_unwind_paths: config.include_unwind_paths,
            include_drops: config.include_drops,
            max_witness_depth: config.max_call_depth,
            ..SolverConfig::default()
        };
        let result = solve(&extractor.graph, &solver_config);
        let local_trait_impls = collect_local_trait_impl_summaries(
            tcx,
            &extractor.local_nodes,
            &extractor.inherited_default_nodes,
            &extractor.graph,
            &result,
        );
        let polymorphic_body_instances = extractor.polymorphic_body_instances();
        let mut unresolved_virtual_methods: Vec<UnresolvedTraitMethod> = extractor
            .unresolved_virtual_methods
            .iter()
            .map(|&def_id| UnresolvedTraitMethod {
                cache_key: canonical_def_key(tcx, def_id),
                def_path: extractor.names.model_path(def_id),
            })
            .collect();
        unresolved_virtual_methods.sort();

        Self {
            graph: extractor.graph,
            result,
            edge_spans: extractor.edge_spans,
            edge_owners: extractor.edge_owners,
            local_nodes: extractor.local_nodes,
            async_bodies: extractor.async_bodies,
            derive_owners: extractor.derive_owners,
            alloc_free_owners: extractor.alloc_free_owners,
            local_trait_impls,
            unresolved_virtual_methods,
            polymorphic_body_instances,
            _marker: std::marker::PhantomData,
        }
    }
}

/// A function instance that waits for the walk of its body.
struct WorkItem<'tcx> {
    node_id: NodeId,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    depth: usize,
    spec_ctx: SpecContext<'tcx>,
    spec_depth: usize,
}

/// The modeled collection operation of a modeled `CallGraph` node and the companion calls of its
/// model, so a call of the node never repeats `build_call_type_context` or `models.lookup`.
#[derive(Debug, Clone)]
pub(super) struct ModeledCallMeta {
    pub(super) op: CollectionOp,
    pub(super) elem_size: AbstractSize,
    pub(super) companion: CompanionKind,
}

/// The state of the walk of one crate.
struct MirExtractor<'cfg, 'tcx> {
    tcx: TyCtxt<'tcx>,
    names: Names<'tcx>,
    models: ModelRegistry,
    assume: AssumeRules,
    cached_summaries: FxHashMap<&'cfg str, &'cfg CachedFunctionSummary>,
    cha_index: Option<&'cfg WorkspaceChaIndex>,
    max_call_depth: usize,
    include_drops: bool,
    graph: CallGraph,
    /// Fast lookup from an unspecialized `Instance` and the type parameters that its caller knows
    /// to need no drop ([`drops::caller_drop_free_params`]) to its `NodeId` (avoids formatting
    /// keys on repeated calls).
    instance_nodes: FxHashMap<(Instance<'tcx>, &'tcx List<Ty<'tcx>>), NodeId>,
    modeled_meta: FxHashMap<NodeId, ModeledCallMeta>,
    visited: FxHashSet<NodeId>,
    worklist: VecDeque<WorkItem<'tcx>>,
    spec_counts: FxHashMap<String, usize>,
    edge_spans: FxHashMap<EdgeId, Span>,
    edge_owners: FxHashMap<EdgeId, LocalDefId>,
    local_nodes: FxHashMap<LocalDefId, NodeId>,
    async_bodies: FxHashMap<NodeId, NodeId>,
    inherited_default_nodes: Vec<(String, DefId, NodeId)>,
    /// The trait methods of the `dyn Trait` and type-parameter calls that stay unresolved.
    unresolved_virtual_methods: FxHashSet<DefId>,
    derive_owners: FxHashSet<LocalDefId>,
    alloc_free_owners: FxHashSet<LocalDefId>,
    indirect_index: CrateIndirectIndex<'tcx>,
    /// The items of the in-place collect of the standard library, found at the first `collect`.
    in_place_items: OnceCell<Option<InPlaceItems>>,
}

impl<'cfg, 'tcx> MirExtractor<'cfg, 'tcx> {
    fn new(tcx: TyCtxt<'tcx>, config: &'cfg ExtractorConfig) -> Self {
        let total_cached: usize = config
            .external_caches
            .iter()
            .map(|c| c.summaries.len())
            .sum();
        let mut cached_summaries = FxHashMap::with_capacity_and_hasher(total_cached, FxBuildHasher);
        for cache in &config.external_caches {
            for (k, v) in &cache.summaries {
                cached_summaries.insert(k.as_str(), v);
            }
        }
        Self {
            tcx,
            models: ModelRegistry::new(config.custom_allocators.clone()),
            names: Names::new(tcx),
            assume: AssumeRules::new(config.assume_alloc_free.iter().map(String::as_str)),
            cached_summaries,
            cha_index: config.cha_index.as_ref(),
            max_call_depth: config.max_call_depth,
            include_drops: config.include_drops,
            graph: CallGraph::new(),
            instance_nodes: FxHashMap::default(),
            modeled_meta: FxHashMap::default(),
            visited: FxHashSet::default(),
            worklist: VecDeque::new(),
            spec_counts: FxHashMap::default(),
            edge_spans: FxHashMap::default(),
            edge_owners: FxHashMap::default(),
            local_nodes: FxHashMap::default(),
            async_bodies: FxHashMap::default(),
            inherited_default_nodes: Vec::new(),
            unresolved_virtual_methods: FxHashSet::default(),
            derive_owners: FxHashSet::default(),
            alloc_free_owners: FxHashSet::default(),
            indirect_index: CrateIndirectIndex::build(tcx, config.max_fn_targets),
            in_place_items: OnceCell::new(),
        }
    }

    fn discover_local_crate(&mut self) {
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
            self.enqueue(node_id, instance, typing_env, 0, SpecContext::new(), 0);
        }
        for (&body, &body_node) in &self.local_nodes {
            if self.tcx.def_kind(body) == DefKind::Closure
                && let Some(CoroutineKind::Desugared(_, CoroutineSource::Fn)) =
                    self.tcx.coroutine_kind(body)
                && let Some(&item_node) = self.local_nodes.get(&self.tcx.local_parent(body))
            {
                self.async_bodies.insert(item_node, body_node);
            }
        }

        // Also analyze the trait default methods that the local impls inherit, so the
        // `--closed-world` workspace CHA sees them alongside overridden methods.
        for (trait_method_key, impl_def_id, inst, env) in
            discover_inherited_default_methods(self.tcx)
        {
            let node_id = self.register_instance(inst, env, false, None);
            self.inherited_default_nodes
                .push((trait_method_key, impl_def_id, node_id));
            if !self.graph.node(node_id).is_model_derived {
                self.enqueue(node_id, inst, env, 0, SpecContext::new(), 0);
            }
        }
    }

    /// The monomorphic instances of other crates' generic functions that the walk entered, of
    /// those whose cached polymorphic summary (under the canonical path of the function) is
    /// incomplete only through its type parameters.
    fn polymorphic_body_instances(&self) -> Vec<NodeId> {
        if self.cached_summaries.is_empty() {
            return Vec::new();
        }
        self.graph
            .nodes()
            .iter()
            .filter(|node| {
                !node.is_local
                    && node.has_body
                    && !node.is_model_derived
                    && node.is_generic
                    && !node.is_polymorphic
                    && self
                        .cached_summaries
                        .get(node.cache_key.as_str())
                        .is_some_and(|body| {
                            body.incomplete_reason == Some(IncompleteReason::TypeParameter)
                        })
            })
            .map(|node| node.id)
            .collect()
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
        depth: usize,
        spec_ctx: SpecContext<'tcx>,
        spec_depth: usize,
    ) {
        if !self.visited.contains(&node_id) {
            self.worklist.push_back(WorkItem {
                node_id,
                instance,
                typing_env,
                depth,
                spec_ctx,
                spec_depth,
            });
        }
    }

    /// Applies a Layer 1/2 [`ModelLookup`] result to `node_id` and records [`ModeledCallMeta`]
    /// for semantic collection models. Shared by `register_instance` and `resolve_without_instance`.
    pub(super) fn apply_model_lookup(
        &mut self,
        node_id: NodeId,
        lookup: ModelLookup,
        type_ctx: &CallTypeContext,
    ) {
        let node = self.graph.node_mut(node_id);
        node.is_model_derived = true;
        match lookup {
            ModelLookup::Terminal(term) => {
                node.local_effects = term.effects;
                node.local_fact = Some(LocalEffectFact {
                    kind: term.allocation_kind(),
                    size: term.size,
                    predicate: term.predicate,
                    head_span: None,
                    witness_tail: vec![WitnessFrame::named(term.canonical_name)],
                });
            }
            ModelLookup::Semantic(sem) => {
                let op = sem.op;
                let elem_size = op.fixed_elem_size().unwrap_or_else(|| {
                    type_ctx
                        .elem_size
                        .map_or_else(|| sem.size.clone(), AbstractSize::from_bytes)
                });
                node.local_effects = sem.effects;
                if !sem.effects.is_allocation_free() {
                    node.local_fact = Some(LocalEffectFact {
                        kind: sem.allocation_kind(),
                        size: sem.size,
                        predicate: sem.predicate,
                        head_span: None,
                        witness_tail: sem
                            .witness_tail
                            .into_iter()
                            .map(WitnessFrame::named)
                            .collect(),
                    });
                }
                self.modeled_meta.insert(
                    node_id,
                    ModeledCallMeta {
                        op,
                        elem_size,
                        companion: sem.companion,
                    },
                );
            }
        }
    }

    /// The node of `instance` under `typing_env`, a local root when `is_local`, or of its 1-CFA
    /// specialization whose key is `spec_key`. A polymorphic instance whose caller knows more of
    /// its type parameters to need no drop than its declaration gets a node for those facts, which
    /// is no local root either. A new node gets the effects of the rule that describes the
    /// instance without its body ([`MirExtractor::bodyless`]), else of a foreign function, else
    /// none yet: the walk enters its body.
    fn register_instance(
        &mut self,
        instance: Instance<'tcx>,
        typing_env: TypingEnv<'tcx>,
        is_local: bool,
        spec_key: Option<InstanceKey>,
    ) -> NodeId {
        let specialized = spec_key.is_some();
        let drop_free = if specialized {
            List::empty()
        } else {
            drops::caller_drop_free_params(self.tcx, instance, typing_env)
        };
        let key = if let Some(key) = spec_key {
            key
        } else if let Some(&existing) = self.instance_nodes.get(&(instance, drop_free)) {
            return existing;
        } else {
            let mut key = self.names.instance_key(instance);
            key.push_drop_free(drop_free);
            key
        };
        if let Some(existing) = self.graph.get_node_by_key(&key.key) {
            if !specialized {
                self.instance_nodes.insert((instance, drop_free), existing);
            }
            return existing;
        }

        let callee = self.callee(instance, typing_env, key);
        let summaries = if is_local {
            Summaries::None
        } else {
            Summaries::Instance { specialized }
        };
        let rule = self.bodyless(&callee, summaries);
        let is_foreign = callee.is_foreign;
        // Never mark 1-CFA specialized clones or the nodes of a caller's facts as local roots so
        // `CrateReport.functions` counts each local function exactly once.
        let node_id =
            self.insert_callee_node(callee, is_local && !specialized && drop_free.is_empty());
        if !specialized {
            self.instance_nodes.insert((instance, drop_free), node_id);
        }
        match rule {
            Some(rule) => self.apply_bodyless(node_id, rule),
            // An `extern "C"` function without a rule: unknown, as no body tells its effects.
            None if is_foreign => {
                let node = self.graph.node_mut(node_id);
                let witness = WitnessFrame::named(format!("{} (FFI)", node.def_path));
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
}
