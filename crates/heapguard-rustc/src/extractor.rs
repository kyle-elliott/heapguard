//! The MIR walk of a crate: the call graph of its functions and of the instances that they
//! reach, and the solve of their allocation effects.
//!
//! [`MirExtractor`] registers each function instance as a node ([`register_instance`]) whose
//! effects come from a model, a cached summary or an assumption, or from its body
//! ([`body`]); [`resolve`] finds the callee of each call.
//!
//! [`register_instance`]: MirExtractor::register_instance

mod body;
mod drops;
mod facts;
mod in_place;
mod names;
mod resolve;

use crate::assume::{AssumeRules, CalleeNames};
use crate::cha::{collect_local_trait_impl_summaries, discover_inherited_default_methods};
use crate::cold::mark_cold_only_closures;
use crate::indirect::{CrateIndirectIndex, ParamSpec, SpecContext, format_spec_suffix};
use crate::rustc_util::{
    SysrootCrate, apply_cached_summary, canonical_def_key, is_analyzable_body_owner, is_intrinsic,
    polymorphic_instance,
};
use crate::span::to_source_span;
use facts::{build_call_type_context, has_alloc_free_marker, is_known_pure_stdlib};
use heapguard_analysis::{
    AnalysisResult, CallGraph, EdgeId, IncompleteReason, LocalEffectFact, NodeId, SolverConfig,
    WitnessFrame, solve,
};
use heapguard_models::{
    AbstractPredicate, AbstractSize, AllocationKind, CallTypeContext, CollectionOp, CompanionKind,
    EffectSummary, ModelLookup, ModelRegistry, classify_extended_effects, has_dependency_models,
    is_pure_foreign_function,
};
use heapguard_report::{
    CachedFunctionSummary, CrateSummaryCache, DEFAULT_MAX_FN_TARGETS, TraitImplSummary,
    UnresolvedTraitMethod, WorkspaceChaIndex,
};
use in_place::{InPlaceItems, is_vec_collect};
use names::{Names, strip_global_alloc_suffix};
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{DefId, LocalDefId};
use rustc_hir::{CoroutineKind, CoroutineSource};
use rustc_middle::middle::codegen_fn_attrs::CodegenFnAttrFlags;
use rustc_middle::ty::{Instance, TyCtxt, TypeVisitableExt, TypingEnv};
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

/// Metadata cached per modeled `CallGraph` node so `finalize_resolved_instance` never repeats
/// `build_call_type_context` or `models.lookup`.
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
    /// Fast lookup from unspecialized `Instance` to `NodeId` (avoids formatting keys on repeated calls).
    instance_nodes: FxHashMap<Instance<'tcx>, NodeId>,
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
            models: ModelRegistry::new("nightly-2026", config.custom_allocators.clone()),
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
            let node_id = self.register_instance(instance, typing_env, true, &[]);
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
            let node_id = self.register_instance(inst, env, false, &[]);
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
    ) -> Option<(CollectionOp, AbstractSize)> {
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
                None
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
                        elem_size: elem_size.clone(),
                        companion: sem.companion,
                    },
                );
                Some((op, elem_size))
            }
        }
    }

    /// Whether a model or an allocator terminal of [`ModelRegistry::lookup`] may describe the
    /// function `def_id` of the sysroot crate `sysroot`: a function of a sysroot crate, a foreign
    /// function, one with a link symbol, one of a dependency crate with models, or any function
    /// when the user names allocators. Elsewhere a path that happens to match a model is the
    /// user's own function, whose body the walk analyzes.
    fn may_have_model(
        &self,
        def_id: DefId,
        sysroot: Option<SysrootCrate>,
        is_foreign: bool,
        has_link_symbol: bool,
    ) -> bool {
        sysroot.is_some()
            || is_foreign
            || has_link_symbol
            || !self.models.custom_allocators.is_empty()
            || (!def_id.is_local()
                && has_dependency_models(self.tcx.crate_name(def_id.krate).as_str()))
    }

    fn register_instance(
        &mut self,
        instance: Instance<'tcx>,
        typing_env: TypingEnv<'tcx>,
        is_local: bool,
        spec_ctx: &[(usize, ParamSpec<'tcx>)],
    ) -> NodeId {
        if spec_ctx.is_empty()
            && let Some(&existing) = self.instance_nodes.get(&instance)
        {
            return existing;
        }
        let base = self.names.instance_key(instance);
        let spec_key = (!spec_ctx.is_empty())
            .then(|| format!("{}{}", base.key, format_spec_suffix(self.tcx, spec_ctx)));
        let key: &str = spec_key.as_deref().unwrap_or(&base.key);

        if let Some(existing) = self.graph.get_node_by_key(key) {
            if spec_ctx.is_empty() {
                self.instance_nodes.insert(instance, existing);
            }
            return existing;
        }

        let def_id = instance.def_id();
        let def_path = self.names.model_path(def_id);
        let display_name = strip_global_alloc_suffix(base.name().to_owned());
        // Never mark 1-CFA specialized clones as local roots so `CrateReport.functions`
        // counts each local function exactly once.
        let effective_local = is_local && spec_ctx.is_empty();

        let node_id = self.graph.get_or_insert_node(
            key,
            display_name.as_str(),
            def_path.as_str(),
            effective_local,
        );
        if spec_ctx.is_empty() {
            self.instance_nodes.insert(instance, node_id);
        }
        let cache_key = canonical_def_key(self.tcx, def_id);
        let span = self.tcx.def_span(def_id);
        let is_foreign_ffi = self.tcx.is_foreign_item(def_id);
        let fn_attrs = self.tcx.codegen_fn_attrs(def_id);
        let sysroot = SysrootCrate::of(self.tcx, def_id.krate);
        let in_std = sysroot.is_some_and(SysrootCrate::is_stdlib);
        let is_generic =
            instance.args.types().next().is_some() || instance.args.consts().next().is_some();

        {
            let node = self.graph.node_mut(node_id);
            node.span = to_source_span(self.tcx, span);
            node.is_generic = is_generic;
            node.is_polymorphic = instance.args.has_non_region_param();
            // Classify auxiliary non-heap effects (atomics, locks, blocking, panics, I/O, FFI)
            node.local_extended = classify_extended_effects(&def_path, is_foreign_ffi);
            // Calls into a `#[cold]` function are cold. Not those of the standard library: its cold
            // functions are the amortized growth of collections (`finish_grow`), which a hot path
            // pays; its panics are cold anyway, as diverging calls.
            node.is_cold = sysroot.is_none() && fn_attrs.flags.contains(CodegenFnAttrFlags::COLD);
        }

        // 1. Check Layer 1 allocator terminals & Layer 2 stdlib semantic models
        let link_sym = fn_attrs
            .symbol_name
            .as_ref()
            .map(rustc_span::Symbol::as_str);

        // 0. The user's trust (`--assume-alloc-free` / `heapguard.toml`) overrides the models.
        if self.assume.trusts_callee(&CalleeNames {
            def_path: &def_path,
            cache_key: &cache_key,
            display: &display_name,
            link_symbol: link_sym,
        }) {
            let node = self.graph.node_mut(node_id);
            node.cache_key = cache_key;
            node.is_model_derived = true;
            node.local_effects = EffectSummary::bottom();
            return node_id;
        }

        if self.may_have_model(def_id, sysroot, is_foreign_ffi, link_sym.is_some()) {
            let mut type_ctx = if in_std {
                build_call_type_context(self.tcx, &self.names, typing_env, instance, &def_path)
            } else {
                CallTypeContext::default()
            };
            if in_std
                && is_vec_collect(self.tcx, def_id)
                && let Some(items) = self
                    .in_place_items
                    .get_or_init(|| InPlaceItems::find(self.tcx))
            {
                type_ctx.in_place_collect = items.facts(self.tcx, typing_env, instance);
            }

            if let Some(lookup) = self.models.lookup(&def_path, link_sym, &type_ctx) {
                self.graph.node_mut(node_id).cache_key = cache_key;
                self.apply_model_lookup(node_id, lookup, &type_ctx);
                return node_id;
            }
        }

        // 2. Check cross-crate cached summaries (only for external/upstream crates, and skip
        //    when we have a 1-CFA specialization with available MIR so we analyze the
        //    specialized body instead of using an unspecialized summary!). The summary of a
        //    generic function under its path is the polymorphic one, where calls through its type
        //    parameters are unknown: an instance with MIR is analyzed with its own arguments.
        let mir_available = self.tcx.is_mir_available(def_id);
        let generic_with_mir = mir_available && is_generic;
        if !is_local && (spec_ctx.is_empty() || !mir_available) {
            let by_instance = self.cached_summaries.get(key);
            let cached_opt = if generic_with_mir {
                by_instance
            } else {
                self.cached_summaries
                    .get(cache_key.as_str())
                    .or(by_instance)
                    .or_else(|| self.cached_summaries.get(def_path.as_str()))
            }
            .copied();
            if let Some(cached) = cached_opt {
                let node = self.graph.node_mut(node_id);
                node.cache_key = cache_key;
                apply_cached_summary(node, cached);
                return node_id;
            }
        }

        self.graph.node_mut(node_id).cache_key = cache_key;

        // 3. Check compiler intrinsics, tuple-struct/enum variant constructors, and known pure
        //    stdlib primitives
        if is_intrinsic(instance)
            || matches!(self.tcx.def_kind(def_id), DefKind::Ctor(..))
            || is_known_pure_stdlib(self.tcx, def_id, &def_path, Some(instance.args))
            || (is_foreign_ffi
                && is_pure_foreign_function(
                    self.tcx.crate_name(def_id.krate).as_str(),
                    self.tcx.item_name(def_id).as_str(),
                ))
        {
            let node = self.graph.node_mut(node_id);
            node.is_model_derived = true;
            node.local_effects = EffectSummary::bottom();
            return node_id;
        }

        // 4. Mark `extern "C"` FFI items with ForeignFunction predicate cleanly
        if is_foreign_ffi {
            let node = self.graph.node_mut(node_id);
            node.has_body = false;
            node.local_effects = EffectSummary::unknown();
            node.local_fact = Some(LocalEffectFact {
                kind: AllocationKind::Unknown,
                size: AbstractSize::Unknown,
                predicate: AbstractPredicate::ForeignFunction,
                head_span: None,
                witness_tail: vec![WitnessFrame::named(format!("{def_path} (FFI)"))],
            });
            return node_id;
        }

        node_id
    }
}
