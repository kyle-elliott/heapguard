use crate::cha::{
    MAX_WORKSPACE_CHA_TARGETS, canonical_def_key, collect_local_trait_impl_summaries,
    discover_inherited_default_methods, resolve_local_cha_targets,
};
use crate::indirect::{
    CrateIndirectIndex, LocalIndirectFacts, MAX_SPEC_DEPTH, MAX_SPECS_PER_NODE, SpecContext,
    build_call_spec_context, filter_compatible_fn_targets, format_spec_suffix,
};
use crate::mir_lower::{
    MirCollectionCallInfo, compute_must_execute_blocks, local_debug_name, lower_mir_to_cfg,
    operand_const_u64,
};
use crate::span::{project_to_user_span, to_source_span};
use heapguard_analysis::{
    AnalysisResult, CallGraph, CallTarget, EdgeId, LocalEffectFact, NodeId, RefinedCallEffect,
    SolverConfig, interpret_cfg, solve,
};
use heapguard_models::{
    AbstractPredicate, AbstractSize, AllocationKind, CallTypeContext, CollectionOp, EffectSummary,
    ExtendedEffects, HeapEffects, ModelLookup, ModelRegistry, UnresolvedReason,
    classify_extended_effects,
};
use heapguard_report::{CrateSummaryCache, TraitImplSummary, WorkspaceChaIndex};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def_id::{DefId, LocalDefId};
use rustc_middle::middle::codegen_fn_attrs::CodegenFnAttrFlags;
use rustc_middle::mir::{self, BasicBlock, Body, Operand, TerminatorKind};
use rustc_middle::ty::{
    self, EarlyBinder, GenericArgs, Instance, InstanceKind, Ty, TyCtxt, TyKind, TypingEnv,
};
use rustc_span::{Span, Spanned};
use std::collections::{BTreeMap, VecDeque};

/// Configuration for the rustc MIR extractor & analyzer.
#[derive(Debug, Clone)]
pub struct ExtractorConfig {
    pub max_call_depth: usize,
    pub include_unwind_paths: bool,
    pub include_drops: bool,
    pub custom_allocators: Vec<String>,
    pub assume_alloc_free: Vec<String>,
    pub external_caches: Vec<CrateSummaryCache>,
    pub cha_index: Option<WorkspaceChaIndex>,
}

impl Default for ExtractorConfig {
    fn default() -> Self {
        Self {
            max_call_depth: 32,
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
pub struct CrateAnalysis<'tcx> {
    pub graph: CallGraph,
    pub result: AnalysisResult,
    /// Maps each call edge in the graph back to its projected rustc `Span` (for diagnostics).
    pub edge_spans: FxHashMap<EdgeId, Span>,
    /// Maps each call edge to the `LocalDefId` of the enclosing local function.
    pub edge_owners: FxHashMap<EdgeId, LocalDefId>,
    /// Maps each local `LocalDefId` to its root `NodeId` in the call graph.
    pub local_nodes: FxHashMap<LocalDefId, NodeId>,
    /// True for local nodes whose item definition originates from a `#[derive(...)]` macro.
    pub derive_owners: FxHashSet<LocalDefId>,
    /// Local functions annotated in-source with `#[doc(alias = "heapguard::alloc_free")]`
    /// or `/// @heapguard:alloc_free`.
    pub alloc_free_owners: FxHashSet<LocalDefId>,
    /// Exported local trait-impl method summaries for `--closed-world` workspace CHA.
    pub local_trait_impls: BTreeMap<String, Vec<TraitImplSummary>>,
    /// Canonical trait-method keys of unresolved `Virtual` (`dyn Trait`) calls in this crate.
    pub unresolved_virtual_methods: Vec<String>,
    _marker: std::marker::PhantomData<&'tcx ()>,
}

impl<'tcx> CrateAnalysis<'tcx> {
    /// Run full demand-driven MIR extraction, abstract interpretation, and interprocedural
    /// SCC fixed-point solving across the entire local crate.
    pub fn analyze_crate(tcx: TyCtxt<'tcx>, config: &ExtractorConfig) -> Self {
        let mut extractor = MirExtractor::new(tcx, config);
        extractor.discover_local_crate();
        extractor.run_worklist();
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
        let mut unresolved_virtual_methods: Vec<String> =
            extractor.unresolved_virtual_methods.into_iter().collect();
        unresolved_virtual_methods.sort();

        Self {
            graph: extractor.graph,
            result,
            edge_spans: extractor.edge_spans,
            edge_owners: extractor.edge_owners,
            local_nodes: extractor.local_nodes,
            derive_owners: extractor.derive_owners,
            alloc_free_owners: extractor.alloc_free_owners,
            local_trait_impls,
            unresolved_virtual_methods,
            _marker: std::marker::PhantomData,
        }
    }
}

struct WorkItem<'tcx> {
    node_id: NodeId,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    depth: usize,
    spec_ctx: SpecContext<'tcx>,
    spec_depth: usize,
}

struct MirExtractor<'cfg, 'tcx> {
    tcx: TyCtxt<'tcx>,
    models: ModelRegistry,
    assume_alloc_free: Vec<String>,
    cached_summaries: FxHashMap<&'cfg str, &'cfg heapguard_report::CachedFunctionSummary>,
    cha_index: Option<&'cfg WorkspaceChaIndex>,
    max_call_depth: usize,
    include_drops: bool,
    graph: CallGraph,
    visited: FxHashSet<NodeId>,
    worklist: VecDeque<WorkItem<'tcx>>,
    spec_counts: FxHashMap<String, usize>,
    edge_spans: FxHashMap<EdgeId, Span>,
    edge_owners: FxHashMap<EdgeId, LocalDefId>,
    local_nodes: FxHashMap<LocalDefId, NodeId>,
    inherited_default_nodes: Vec<(String, DefId, NodeId)>,
    unresolved_virtual_methods: FxHashSet<String>,
    derive_owners: FxHashSet<LocalDefId>,
    alloc_free_owners: FxHashSet<LocalDefId>,
    indirect_index: CrateIndirectIndex<'tcx>,
}

impl<'cfg, 'tcx> MirExtractor<'cfg, 'tcx> {
    fn new(tcx: TyCtxt<'tcx>, config: &'cfg ExtractorConfig) -> Self {
        let total_cached: usize = config.external_caches.iter().map(|c| c.summaries.len()).sum();
        let mut cached_summaries =
            FxHashMap::with_capacity_and_hasher(total_cached, Default::default());
        for cache in &config.external_caches {
            for (k, v) in &cache.summaries {
                cached_summaries.insert(k.as_str(), v);
            }
        }
        Self {
            tcx,
            models: ModelRegistry::new("nightly-2026", config.custom_allocators.clone()),
            assume_alloc_free: config
                .assume_alloc_free
                .iter()
                .map(|p| heapguard_models::normalize_def_path(p))
                .filter(|p| !p.is_empty())
                .collect(),
            cached_summaries,
            cha_index: config.cha_index.as_ref(),
            max_call_depth: config.max_call_depth,
            include_drops: config.include_drops,
            graph: CallGraph::new(),
            visited: FxHashSet::default(),
            worklist: VecDeque::new(),
            spec_counts: FxHashMap::default(),
            edge_spans: FxHashMap::default(),
            edge_owners: FxHashMap::default(),
            local_nodes: FxHashMap::default(),
            inherited_default_nodes: Vec::new(),
            unresolved_virtual_methods: FxHashSet::default(),
            derive_owners: FxHashSet::default(),
            alloc_free_owners: FxHashSet::default(),
            indirect_index: CrateIndirectIndex::build(tcx),
        }
    }

    fn is_assumed_alloc_free(
        &self,
        def_path: &str,
        cache_key: &str,
        link_symbol: Option<&str>,
    ) -> bool {
        if self.assume_alloc_free.is_empty() {
            return false;
        }
        let norm_def = heapguard_models::normalize_def_path(def_path);
        let norm_cache = heapguard_models::normalize_def_path(cache_key);
        self.assume_alloc_free.iter().any(|pat| {
            let matches_path = |s: &str| {
                s == pat.as_str()
                    || (s.len() > pat.len() + 2
                        && s.ends_with(pat.as_str())
                        && s[..s.len() - pat.len()].ends_with("::"))
            };
            matches_path(&norm_def)
                || matches_path(&norm_cache)
                || link_symbol.is_some_and(|sym| sym == pat.as_str())
        })
    }

    fn discover_local_crate(&mut self) {
        for local_def_id in self.tcx.hir_body_owners() {
            let def_id = local_def_id.to_def_id();
            if !self.tcx.is_mir_available(def_id) {
                continue;
            }
            let def_kind = self.tcx.def_kind(def_id);
            if !matches!(
                def_kind,
                rustc_hir::def::DefKind::Fn
                    | rustc_hir::def::DefKind::AssocFn
                    | rustc_hir::def::DefKind::Closure
                    | rustc_hir::def::DefKind::SyntheticCoroutineBody
            ) {
                continue;
            }

            if crate::span::is_from_derive_macro(self.tcx.def_span(def_id)) {
                self.derive_owners.insert(local_def_id);
            }
            if has_alloc_free_marker(self.tcx, def_id) {
                self.alloc_free_owners.insert(local_def_id);
            }

            let args = GenericArgs::identity_for_item(self.tcx, def_id);
            let instance = Instance::new_raw(def_id, args);
            let typing_env = TypingEnv::non_body_analysis(self.tcx, def_id);
            let node_id = self.register_instance(instance, typing_env, true, &[]);
            self.local_nodes.insert(local_def_id, node_id);
            self.enqueue(node_id, instance, typing_env, 0, SpecContext::new(), 0);
        }

        // Also analyze inherited trait default methods on concrete local non-stdlib trait impls
        // so `--closed-world` workspace CHA sees them alongside overridden methods.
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

    fn run_worklist(&mut self) {
        while let Some(item) = self.worklist.pop_front() {
            if !self.visited.insert(item.node_id) {
                continue;
            }
            self.analyze_instance(item);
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

    fn register_instance(
        &mut self,
        instance: Instance<'tcx>,
        typing_env: TypingEnv<'tcx>,
        is_local: bool,
        spec_ctx: &[(usize, crate::indirect::ParamSpec<'tcx>)],
    ) -> NodeId {
        let def_id = instance.def_id();
        let def_path =
            canonicalize_stdlib_reexport(self.tcx, def_id, self.tcx.def_path_str(def_id));
        let base_key = format_instance_key(self.tcx, instance);
        let key = if spec_ctx.is_empty() {
            base_key
        } else {
            format!("{base_key}{}", format_spec_suffix(self.tcx, spec_ctx))
        };
        let display_name = format_display_name(self.tcx, instance);
        // Never mark 1-CFA specialized clones as local roots so `CrateReport.functions`
        // counts each local function exactly once.
        let effective_local = is_local && spec_ctx.is_empty();

        if let Some(existing) = self.graph.get_node_by_key(&key) {
            return existing;
        }

        let node_id = self.graph.get_or_insert_node(
            key.clone(),
            display_name,
            def_path.clone(),
            effective_local,
        );
        let cache_key = canonical_cache_key(self.tcx, def_id);
        self.graph.node_mut(node_id).cache_key = cache_key.clone();
        let span = self.tcx.def_span(def_id);
        self.graph.node_mut(node_id).span = to_source_span(self.tcx, span);

        // Classify auxiliary non-heap effects (atomics, locks, blocking, panics, I/O, FFI)
        let is_foreign_ffi = self.tcx.is_foreign_item(def_id);
        self.graph.node_mut(node_id).local_extended =
            classify_extended_effects(&def_path, is_foreign_ffi);

        // Calls into a `#[cold]` function are cold. Not those of the standard library: its cold
        // functions are the amortized growth of collections (`finish_grow`), which a hot path
        // pays; its panics are cold anyway, as diverging calls.
        let fn_attrs = self.tcx.codegen_fn_attrs(def_id);
        let in_std = matches!(self.tcx.crate_name(def_id.krate).as_str(), "core" | "alloc" | "std");
        self.graph.node_mut(node_id).is_cold =
            !in_std && fn_attrs.flags.contains(CodegenFnAttrFlags::COLD);

        // 1. Check Layer 1 allocator terminals & Layer 2 stdlib semantic models
        let link_sym = fn_attrs.symbol_name.map(|s| s.as_str().to_owned());
        let type_ctx = build_call_type_context(self.tcx, typing_env, instance);

        if let Some(lookup) = self.models.lookup(&def_path, link_sym.as_deref(), &type_ctx) {
            let node = self.graph.node_mut(node_id);
            node.is_model_derived = true;
            match lookup {
                ModelLookup::Terminal(term) => {
                    node.local_effects = term.effects;
                    node.local_fact = Some(LocalEffectFact {
                        kind: term.allocation_kind,
                        size: term.size,
                        predicate: term.predicate,
                        witness_tail: vec![term.canonical_name],
                    });
                }
                ModelLookup::Semantic(sem) => {
                    node.local_effects = sem.effects;
                    if !sem.effects.is_allocation_free() {
                        node.local_fact = Some(LocalEffectFact {
                            kind: sem.kind,
                            size: sem.size,
                            predicate: sem.predicate,
                            witness_tail: sem.witness_tail,
                        });
                    }
                }
            }
            return node_id;
        }

        // 2. Check cross-crate cached summaries (only for external/upstream crates, and skip
        //    when we have a 1-CFA specialization with available MIR so we analyze the
        //    specialized body instead of using an unspecialized summary!). The summary of a
        //    generic function under its path is the polymorphic one, where calls through its type
        //    parameters are unknown: an instance with MIR is analyzed with its own arguments.
        let mir_available = self.tcx.is_mir_available(def_id);
        let generic_with_mir = mir_available
            && (instance.args.types().next().is_some() || instance.args.consts().next().is_some());
        if !is_local && (spec_ctx.is_empty() || !mir_available) {
            let by_instance = self.cached_summaries.get(key.as_str());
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
                node.is_model_derived = true;
                node.local_effects = cached.effects;
                node.local_extended |= cached.extended_effects;
                // Calls into a function that allocates only on cold paths are cold.
                node.is_cold |= !cached.effects.is_allocation_free()
                    && cached.hot_effects.is_some_and(|hot| hot.is_allocation_free());
                if !cached.effects.is_allocation_free() {
                    node.local_fact = Some(LocalEffectFact {
                        kind: if cached.call_edges > 0 {
                            AllocationKind::Transitive
                        } else {
                            AllocationKind::Conditional
                        },
                        size: AbstractSize::Unknown,
                        predicate: AbstractPredicate::Unknown,
                        witness_tail: cached.witness_frames.clone(),
                    });
                }
                return node_id;
            }
        }

        // 3. Check compiler intrinsics, tuple-struct/enum variant constructors, user-trusted pure
        //    functions (`--assume-alloc-free` / `heapguard.toml`), and known pure stdlib primitives
        if matches!(
            instance.def,
            InstanceKind::Intrinsic(_) | InstanceKind::LlvmIntrinsic(_)
        ) || matches!(self.tcx.def_kind(def_id), rustc_hir::def::DefKind::Ctor(..))
            || self.is_assumed_alloc_free(&def_path, &cache_key, link_sym.as_deref())
            || is_known_pure_stdlib(self.tcx, def_id, &def_path, Some(instance.args))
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
                witness_tail: vec![format!("{def_path} (FFI)")],
            });
            return node_id;
        }

        node_id
    }

    fn analyze_instance(&mut self, item: WorkItem<'tcx>) {
        if self.graph.node(item.node_id).is_model_derived {
            return;
        }
        let def_id = item.instance.def_id();

        let mir_body: Option<&Body<'tcx>> = match item.instance.def {
            InstanceKind::Item(id) => {
                if self.tcx.is_mir_available(id) {
                    Some(self.tcx.optimized_mir(id))
                } else {
                    None
                }
            }
            InstanceKind::Virtual(_, _) => {
                self.graph.node_mut(item.node_id).local_effects = EffectSummary::unknown();
                return;
            }
            InstanceKind::Intrinsic(_) | InstanceKind::LlvmIntrinsic(_) => {
                self.graph.node_mut(item.node_id).is_model_derived = true;
                self.graph.node_mut(item.node_id).local_effects = EffectSummary::bottom();
                return;
            }
            InstanceKind::Shim(_) => Some(self.tcx.instance_mir(item.instance.def)),
        };

        let Some(body) = mir_body else {
            if !self.graph.node(item.node_id).is_model_derived {
                self.graph.node_mut(item.node_id).has_body = false;
                self.graph.node_mut(item.node_id).local_effects = EffectSummary::unknown();
            }
            return;
        };

        self.graph.node_mut(item.node_id).has_body = true;

        // Only attach user-facing diagnostic spans when analyzing the root local function node
        // (not when analyzing demand-driven monomorphized specializations of a generic function,
        // which report their effects at the caller's callsite!).
        let local_owner = def_id
            .as_local()
            .filter(|owner| self.local_nodes.get(owner) == Some(&item.node_id));
        // Compute unified indirect-call & devirtualization dataflow facts (const/static fn tables,
        // `LocalKey` provenances, `ReifyFnPointer`, local unsizing coercions, and 1-CFA param specs).
        let indirect_facts = LocalIndirectFacts::compute(
            body,
            self.tcx,
            item.instance,
            item.typing_env,
            &item.spec_ctx,
            &self.indirect_index,
        );
        // Compute normal-path post-dominators of `START_BLOCK` for sound `must`-effect analysis!
        let must_exec_blocks = compute_must_execute_blocks(body);
        // Calls that run only on the way to a panic or an `Err` return.
        let cold_calls = crate::cold::cold_call_blocks(self.tcx, body);

        let mut block_calls: FxHashMap<BasicBlock, MirCollectionCallInfo> = FxHashMap::default();

        for (bb, bb_data) in body.basic_blocks.iter_enumerated() {
            let is_unwind = bb_data.is_cleanup;
            let always_exec = !is_unwind && must_exec_blocks.contains(&bb);
            let term = &bb_data.terminator;
            let raw_span = term.source_info.span;
            let proj_span = project_to_user_span(raw_span);
            let source_span = to_source_span(self.tcx, raw_span);

            match &term.kind {
                TerminatorKind::Call { func, args, .. }
                | TerminatorKind::TailCall { func, args, .. } => {
                    let (target, callee_display, maybe_col_op, elem_size, call_ext) = self
                        .resolve_call_target(
                            item.instance,
                            item.typing_env,
                            body,
                            func,
                            args,
                            &indirect_facts,
                            raw_span,
                            item.depth,
                            item.spec_depth,
                        );

                    if callee_display.is_empty() {
                        if !call_ext.is_empty() {
                            self.graph.node_mut(item.node_id).local_extended |= call_ext;
                        }
                        continue;
                    }

                    let is_cold = cold_calls[bb.as_usize()]
                        || match &target {
                            CallTarget::Direct(node) => self.graph.node(*node).is_cold,
                            CallTarget::Indirect(nodes) => {
                                nodes.iter().all(|node| self.graph.node(*node).is_cold)
                            }
                            CallTarget::Unresolved(_) => false,
                        };
                    let edge_id = self.graph.add_edge(
                        item.node_id,
                        target,
                        source_span,
                        callee_display,
                        false,
                        is_unwind,
                    );
                    {
                        let e = self.graph.edge_mut(edge_id);
                        e.always_executed = always_exec;
                        e.extended_effects |= call_ext;
                        e.is_cold = is_cold;
                    }
                    if let Some(owner) = local_owner {
                        self.edge_spans.insert(edge_id, proj_span);
                        self.edge_owners.insert(edge_id, owner);
                    }

                    if let Some(op) = maybe_col_op {
                        block_calls.insert(
                            bb,
                            MirCollectionCallInfo {
                                edge_id,
                                op,
                                elem_size: elem_size.clone(),
                                is_unknown_mutator: false,
                                return_vec_state: None,
                            },
                        );
                        if matches!(
                            op,
                            CollectionOp::VecWithCapacity
                                | CollectionOp::StringWithCapacity
                                | CollectionOp::VecDequeWithCapacity
                                | CollectionOp::VecFromElem
                        ) {
                            let arg_idx = if op == CollectionOp::VecFromElem { 1 } else { 0 };
                            if let Some(arg) = args.get(arg_idx) {
                                if let Some(const_n) =
                                    operand_const_u64(self.tcx, item.typing_env, &arg.node)
                                {
                                    let eff = if const_n == 0 || elem_size == AbstractSize::Zero {
                                        RefinedCallEffect::ProvenAllocationFree {
                                            reason: "zero capacity or ZST".into(),
                                        }
                                    } else {
                                        RefinedCallEffect::DefiniteAllocation {
                                            size: elem_size.mul_const(const_n),
                                            predicate: AbstractPredicate::Always,
                                        }
                                    };
                                    self.graph.edge_mut(edge_id).refined_effect = Some(eff);
                                } else if let Operand::Copy(p) | Operand::Move(p) = &arg.node {
                                    // Symbolic size expression when capacity comes from a named parameter!
                                    if p.projection.is_empty() {
                                        if let Some(param_name) = local_debug_name(body, p.local) {
                                            let sym_size = match &elem_size {
                                                AbstractSize::Exact(1) => {
                                                    AbstractSize::Symbolic(format!("{param_name} bytes"))
                                                }
                                                AbstractSize::Exact(b) => AbstractSize::Symbolic(
                                                    format!("{param_name} * {b} bytes"),
                                                ),
                                                AbstractSize::Symbolic(s) => AbstractSize::Symbolic(
                                                    format!("{param_name} * {s}"),
                                                ),
                                                _ => AbstractSize::Symbolic(param_name),
                                            };
                                            self.graph.edge_mut(edge_id).refined_effect = Some(
                                                RefinedCallEffect::ConditionalAllocation {
                                                    size: sym_size,
                                                    predicate: AbstractPredicate::NonZeroCapacity,
                                                    detail: None,
                                                },
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    } else if local_owner.is_some() {
                        let takes_mut_ref = args.iter().any(|a| {
                            let ty = a.node.ty(body, self.tcx);
                            matches!(ty.kind(), TyKind::Ref(_, _, mir::Mutability::Mut))
                        });
                        if takes_mut_ref {
                            block_calls.insert(
                                bb,
                                MirCollectionCallInfo {
                                    edge_id,
                                    op: CollectionOp::VecNew,
                                    elem_size: AbstractSize::Unknown,
                                    is_unknown_mutator: true,
                                    return_vec_state: None,
                                },
                            );
                        }
                    }
                }
                TerminatorKind::Drop { place, .. } if self.include_drops && !is_unwind => {
                    let place_ty = place.ty(body, self.tcx).ty;
                    let inst_ty = instantiate_ty(self.tcx, item.instance, item.typing_env, place_ty);
                    if let Some(inst_ty) = inst_ty {
                        if inst_ty.needs_drop(self.tcx, item.typing_env)
                            && is_heap_owning_drop_ty(self.tcx, inst_ty)
                        {
                            let drop_key = format!("drop_in_place::<{inst_ty}>");
                            let drop_node = self.graph.get_or_insert_node(
                                drop_key,
                                format!("drop_in_place<{}>", short_type_name(inst_ty)),
                                "core::ptr::drop_in_place",
                                false,
                            );
                            {
                                let n = self.graph.node_mut(drop_node);
                                n.is_model_derived = true;
                                n.local_effects = EffectSummary::definite(HeapEffects::DEALLOCATE);
                                n.local_fact = Some(LocalEffectFact {
                                    kind: AllocationKind::Deallocation,
                                    size: AbstractSize::Unknown,
                                    predicate: AbstractPredicate::Always,
                                    witness_tail: vec!["allocator::deallocate".into()],
                                });
                            }
                            let edge_id = self.graph.add_edge(
                                item.node_id,
                                CallTarget::Direct(drop_node),
                                source_span,
                                format!("drop({})", short_type_name(inst_ty)),
                                true,
                                is_unwind,
                            );
                            if let Some(owner) = local_owner {
                                self.edge_spans.insert(edge_id, proj_span);
                                self.edge_owners.insert(edge_id, owner);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // Run true CFG-based conditional-allocation abstract interpretation on local bodies!
        if local_owner.is_some() && !block_calls.is_empty() {
            let cfg = lower_mir_to_cfg(self.tcx, item.typing_env, body, &block_calls);
            let output = interpret_cfg(&cfg);
            for (edge_id, refined) in output.refinements {
                self.graph.edge_mut(edge_id).refined_effect = Some(refined);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_call_target(
        &mut self,
        caller_instance: Instance<'tcx>,
        caller_typing_env: TypingEnv<'tcx>,
        body: &Body<'tcx>,
        func: &Operand<'tcx>,
        args: &[Spanned<Operand<'tcx>>],
        indirect_facts: &LocalIndirectFacts<'tcx>,
        call_span: Span,
        depth: usize,
        spec_depth: usize,
    ) -> (
        CallTarget,
        String,
        Option<CollectionOp>,
        AbstractSize,
        ExtendedEffects,
    ) {
        let raw_ty = match func {
            Operand::Constant(c) => c.const_.ty(),
            _ => func.ty(body, self.tcx),
        };

        let func_ty =
            instantiate_ty(self.tcx, caller_instance, caller_typing_env, raw_ty).unwrap_or(raw_ty);

        match func_ty.kind() {
            TyKind::FnPtr(..) => {
                let call_sig = func_ty.fn_sig(self.tcx);
                // Attempt sound static resolution via `ReifyFnPointer`, `const`/`static`
                // provenance (`LocalKey`, dispatch tables), or 1-CFA parameter specialization.
                let candidates: Option<Vec<Instance<'tcx>>> = match func {
                    Operand::Copy(p) | Operand::Move(p) => indirect_facts
                        .get_fn_targets(p)
                        .map(|fns| filter_compatible_fn_targets(self.tcx, fns, call_sig)),
                    Operand::Constant(c) => {
                        let f = crate::indirect::extract_const_provenance_facts(
                            self.tcx,
                            caller_instance,
                            caller_typing_env,
                            c.const_,
                            call_span,
                        );
                        if f.fn_targets.is_empty() {
                            None
                        } else {
                            Some(filter_compatible_fn_targets(
                                self.tcx,
                                &f.fn_targets,
                                call_sig,
                            ))
                        }
                    }
                    _ => None,
                };

                if let Some(matched) = candidates {
                    if matched.len() == 1 {
                        let inst = matched[0];
                        let is_mono = !ty::TypeVisitableExt::has_param(&inst.args);
                        let env = if is_mono {
                            TypingEnv::fully_monomorphized()
                        } else {
                            caller_typing_env
                        };
                        return self.finalize_resolved_instance(
                            caller_instance,
                            caller_typing_env,
                            inst,
                            env,
                            is_mono,
                            args,
                            indirect_facts,
                            call_span,
                            depth,
                            spec_depth,
                        );
                    } else if matched.len() > 1 {
                        let mut target_nodes = Vec::with_capacity(matched.len());
                        let mut combined_ext = ExtendedEffects::empty();
                        for inst in matched {
                            let is_mono = !ty::TypeVisitableExt::has_param(&inst.args);
                            let env = if is_mono {
                                TypingEnv::fully_monomorphized()
                            } else {
                                caller_typing_env
                            };
                            let (t, _disp, _op, _sz, ext) = self.finalize_resolved_instance(
                                caller_instance,
                                caller_typing_env,
                                inst,
                                env,
                                is_mono,
                                args,
                                indirect_facts,
                                call_span,
                                depth,
                                spec_depth,
                            );
                            combined_ext |= ext;
                            if let CallTarget::Direct(nid) = t {
                                if !target_nodes.contains(&nid) {
                                    target_nodes.push(nid);
                                }
                            }
                        }
                        if !target_nodes.is_empty() {
                            return (
                                CallTarget::Indirect(target_nodes),
                                "fn_ptr_table".to_owned(),
                                None,
                                AbstractSize::Unknown,
                                combined_ext,
                            );
                        }
                    }
                }

                (
                    CallTarget::Unresolved(UnresolvedReason::FunctionPointer),
                    "fn_ptr".to_owned(),
                    None,
                    AbstractSize::Unknown,
                    ExtendedEffects::empty(),
                )
            }
            TyKind::FnDef(callee_def_id, callee_args_binder) => {
                let callee_args = callee_args_binder.skip_binder();
                let callee_is_monomorphic = !ty::TypeVisitableExt::has_param(&callee_args);
                let resolve_env = if callee_is_monomorphic {
                    TypingEnv::fully_monomorphized()
                } else {
                    caller_typing_env
                };

                let resolved =
                    Instance::try_resolve(self.tcx, resolve_env, *callee_def_id, callee_args);

                match resolved {
                    Ok(Some(callee_inst)) => {
                        if matches!(callee_inst.def, InstanceKind::Virtual(_, _)) {
                            // `core::any::Any::type_id` and `core::error::Error::type_id` return a
                            // compile-time `TypeId` and never heap-allocate.
                            let virt_path = self.tcx.def_path_str(*callee_def_id);
                            if virt_path == "core::any::Any::type_id"
                                || virt_path == "std::any::Any::type_id"
                                || virt_path == "core::error::Error::type_id"
                                || virt_path == "std::error::Error::type_id"
                            {
                                return (
                                    CallTarget::Unresolved(UnresolvedReason::OpaqueExternal),
                                    String::new(),
                                    None,
                                    AbstractSize::Unknown,
                                    ExtendedEffects::empty(),
                                );
                            }
                            // Attempt local / 1-CFA / private-struct-field devirtualization when
                            // receiver came from `&Concrete as &dyn Trait`, `&mut Closure as &mut dyn FnMut`,
                            // `Box<Concrete> as Box<dyn Trait>`, `Formatter`, or a closed private field!
                            if let Some(concrete_tys) = args.first().and_then(|a| match &a.node {
                                Operand::Copy(p) | Operand::Move(p) if p.projection.is_empty() => {
                                    indirect_facts.get_unsize_set(p.local)
                                }
                                _ => None,
                            }) {
                                if concrete_tys.len() == 1 {
                                    let concrete_inner = peel_refs_and_box(concrete_tys[0]);
                                    if !ty::TypeVisitableExt::has_param(&concrete_inner) {
                                        let new_args = self.tcx.mk_args_from_iter(
                                            std::iter::once(ty::GenericArg::from(concrete_inner))
                                                .chain(callee_args.iter().skip(1)),
                                        );
                                        if let Ok(Some(devirt_inst)) = Instance::try_resolve(
                                            self.tcx,
                                            TypingEnv::fully_monomorphized(),
                                            *callee_def_id,
                                            new_args,
                                        ) {
                                            if !matches!(devirt_inst.def, InstanceKind::Virtual(_, _))
                                            {
                                                return self.finalize_resolved_instance(
                                                    caller_instance,
                                                    caller_typing_env,
                                                    devirt_inst,
                                                    TypingEnv::fully_monomorphized(),
                                                    true,
                                                    args,
                                                    indirect_facts,
                                                    call_span,
                                                    depth,
                                                    spec_depth,
                                                );
                                            }
                                        }
                                    }
                                } else if concrete_tys.len() > 1 {
                                    let mut resolved_insts = Vec::with_capacity(concrete_tys.len());
                                    let mut all_ok = true;
                                    for &cty in concrete_tys {
                                        let concrete_inner = peel_refs_and_box(cty);
                                        if ty::TypeVisitableExt::has_param(&concrete_inner) {
                                            all_ok = false;
                                            break;
                                        }
                                        let new_args = self.tcx.mk_args_from_iter(
                                            std::iter::once(ty::GenericArg::from(concrete_inner))
                                                .chain(callee_args.iter().skip(1)),
                                        );
                                        match Instance::try_resolve(
                                            self.tcx,
                                            TypingEnv::fully_monomorphized(),
                                            *callee_def_id,
                                            new_args,
                                        ) {
                                            Ok(Some(devirt_inst))
                                                if !matches!(
                                                    devirt_inst.def,
                                                    InstanceKind::Virtual(_, _)
                                                ) =>
                                            {
                                                if !resolved_insts.contains(&devirt_inst) {
                                                    resolved_insts.push(devirt_inst);
                                                }
                                            }
                                            _ => {
                                                all_ok = false;
                                                break;
                                            }
                                        }
                                    }
                                    if all_ok && !resolved_insts.is_empty() {
                                        let mut target_nodes =
                                            Vec::with_capacity(resolved_insts.len());
                                        let mut combined_ext = ExtendedEffects::empty();
                                        for devirt_inst in resolved_insts {
                                            let (t, _disp, _op, _sz, ext) = self
                                                .finalize_resolved_instance(
                                                    caller_instance,
                                                    caller_typing_env,
                                                    devirt_inst,
                                                    TypingEnv::fully_monomorphized(),
                                                    true,
                                                    args,
                                                    indirect_facts,
                                                    call_span,
                                                    depth,
                                                    spec_depth,
                                                );
                                            combined_ext |= ext;
                                            if let CallTarget::Direct(nid) = t {
                                                if !target_nodes.contains(&nid) {
                                                    target_nodes.push(nid);
                                                }
                                            }
                                        }
                                        if target_nodes.len() == 1 {
                                            return (
                                                CallTarget::Direct(target_nodes[0]),
                                                virt_path,
                                                None,
                                                AbstractSize::Unknown,
                                                combined_ext,
                                            );
                                        } else if target_nodes.len() > 1 {
                                            return (
                                                CallTarget::Indirect(target_nodes),
                                                virt_path,
                                                None,
                                                AbstractSize::Unknown,
                                                combined_ext,
                                            );
                                        }
                                    }
                                }
                            }
                            if let Some(resolved_cha) = self.try_resolve_virtual_cha(
                                caller_instance,
                                caller_typing_env,
                                *callee_def_id,
                                callee_args,
                                &virt_path,
                                args,
                                indirect_facts,
                                call_span,
                                depth,
                                spec_depth,
                            ) {
                                return resolved_cha;
                            }

                            let trait_method_key = canonical_def_key(self.tcx, *callee_def_id);
                            self.unresolved_virtual_methods.insert(trait_method_key);
                            return (
                                CallTarget::Unresolved(UnresolvedReason::DynamicDispatch),
                                virt_path,
                                None,
                                AbstractSize::Unknown,
                                ExtendedEffects::empty(),
                            );
                        }

                        self.finalize_resolved_instance(
                            caller_instance,
                            caller_typing_env,
                            callee_inst,
                            resolve_env,
                            callee_is_monomorphic,
                            args,
                            indirect_facts,
                            call_span,
                            depth,
                            spec_depth,
                        )
                    }
                    Ok(None) => {
                        let def_path = self.tcx.def_path_str(*callee_def_id);
                        let ext = classify_extended_effects(
                            &def_path,
                            self.tcx.is_foreign_item(*callee_def_id),
                        );
                        let type_ctx = CallTypeContext::default();
                        if let Some(sem) = self.models.match_stdlib_model(&def_path, &type_ctx) {
                            let key = format_def_with_args(self.tcx, *callee_def_id, callee_args);
                            let node_id = self.graph.get_or_insert_node(
                                key,
                                def_path.clone(),
                                def_path.clone(),
                                false,
                            );
                            let node = self.graph.node_mut(node_id);
                            node.is_model_derived = true;
                            node.local_effects = sem.effects;
                            node.local_extended |= ext;
                            if !sem.effects.is_allocation_free() {
                                node.local_fact = Some(LocalEffectFact {
                                    kind: sem.kind,
                                    size: sem.size.clone(),
                                    predicate: sem.predicate,
                                    witness_tail: sem.witness_tail,
                                });
                            }
                            return (
                                CallTarget::Direct(node_id),
                                def_path,
                                Some(sem.op),
                                sem.size,
                                ext,
                            );
                        }

                        if matches!(
                            self.tcx.def_kind(*callee_def_id),
                            rustc_hir::def::DefKind::Ctor(..)
                        ) || is_known_pure_stdlib(
                            self.tcx,
                            *callee_def_id,
                            &def_path,
                            Some(callee_args),
                        ) {
                            return (
                                CallTarget::Unresolved(UnresolvedReason::OpaqueExternal),
                                String::new(),
                                None,
                                AbstractSize::Unknown,
                                ext,
                            );
                        }

                        let is_dyn = callee_args
                            .types()
                            .any(|t| matches!(t.peel_refs().kind(), TyKind::Dynamic(..)));
                        if is_dyn {
                            if let Some(resolved_cha) = self.try_resolve_virtual_cha(
                                caller_instance,
                                caller_typing_env,
                                *callee_def_id,
                                callee_args,
                                &def_path,
                                args,
                                indirect_facts,
                                call_span,
                                depth,
                                spec_depth,
                            ) {
                                return resolved_cha;
                            }
                            let trait_method_key = canonical_def_key(self.tcx, *callee_def_id);
                            self.unresolved_virtual_methods.insert(trait_method_key);
                            return (
                                CallTarget::Unresolved(UnresolvedReason::DynamicDispatch),
                                def_path,
                                None,
                                AbstractSize::Unknown,
                                ext,
                            );
                        }

                        // A trait method of a type parameter in a polymorphic body (`source.size()`
                        // with `S: Source`): any implementation may run, so it is unknown unless
                        // CHA closes the trait. Monomorphized instances resolve it to the impl.
                        if ty::TypeVisitableExt::has_param(&callee_args) {
                            let display =
                                self.tcx.def_path_str_with_args(*callee_def_id, callee_args);
                            if let Some(resolved_cha) = self.try_resolve_virtual_cha(
                                caller_instance,
                                caller_typing_env,
                                *callee_def_id,
                                callee_args,
                                &def_path,
                                args,
                                indirect_facts,
                                call_span,
                                depth,
                                spec_depth,
                            ) {
                                return resolved_cha;
                            }
                            let trait_method_key = canonical_def_key(self.tcx, *callee_def_id);
                            self.unresolved_virtual_methods.insert(trait_method_key);
                            return (
                                CallTarget::Unresolved(UnresolvedReason::TypeParameter),
                                display,
                                None,
                                AbstractSize::Unknown,
                                ext,
                            );
                        }

                        (
                            CallTarget::Unresolved(UnresolvedReason::MissingMir),
                            def_path,
                            None,
                            AbstractSize::Unknown,
                            ext,
                        )
                    }
                    Err(_) => (
                        CallTarget::Unresolved(UnresolvedReason::MissingMir),
                        self.tcx.def_path_str(*callee_def_id),
                        None,
                        AbstractSize::Unknown,
                        ExtendedEffects::empty(),
                    ),
                }
            }
            _ => (
                CallTarget::Unresolved(UnresolvedReason::FunctionPointer),
                format!("{func_ty}"),
                None,
                AbstractSize::Unknown,
                ExtendedEffects::empty(),
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn try_resolve_virtual_cha(
        &mut self,
        caller_instance: Instance<'tcx>,
        caller_typing_env: TypingEnv<'tcx>,
        callee_def_id: DefId,
        callee_args: GenericArgs<'tcx>,
        virt_path: &str,
        args: &[Spanned<Operand<'tcx>>],
        indirect_facts: &LocalIndirectFacts<'tcx>,
        call_span: Span,
        depth: usize,
        spec_depth: usize,
    ) -> Option<(
        CallTarget,
        String,
        Option<CollectionOp>,
        AbstractSize,
        ExtendedEffects,
    )> {
        // Layer 3A: Automatic sound CHA for local closed-by-privacy traits
        // (private / `pub(crate)`, sealed `pub` traits, or binary-crate traits).
        if let Some(cha_targets) =
            resolve_local_cha_targets(self.tcx, callee_def_id, callee_args, caller_typing_env)
        {
            let mut target_nodes = Vec::with_capacity(cha_targets.len());
            let mut combined_ext = ExtendedEffects::empty();
            for (inst, env, is_mono) in cha_targets {
                let (t, _disp, _op, _sz, ext) = self.finalize_resolved_instance(
                    caller_instance,
                    caller_typing_env,
                    inst,
                    env,
                    is_mono,
                    args,
                    indirect_facts,
                    call_span,
                    depth,
                    spec_depth,
                );
                combined_ext |= ext;
                if let CallTarget::Direct(nid) = t {
                    if !target_nodes.contains(&nid) {
                        target_nodes.push(nid);
                    }
                }
            }
            if target_nodes.len() == 1 {
                return Some((
                    CallTarget::Direct(target_nodes[0]),
                    virt_path.to_owned(),
                    None,
                    AbstractSize::Unknown,
                    combined_ext,
                ));
            } else if !target_nodes.is_empty() {
                return Some((
                    CallTarget::Indirect(target_nodes),
                    virt_path.to_owned(),
                    None,
                    AbstractSize::Unknown,
                    combined_ext,
                ));
            }
        }

        // Layer 3B: Opt-in workspace closed-world CHA index lookup
        let trait_method_key = canonical_def_key(self.tcx, callee_def_id);
        let cha_entries = self
            .cha_index
            .and_then(|idx| idx.lookup(&trait_method_key, virt_path))
            .filter(|entries| entries.len() <= MAX_WORKSPACE_CHA_TARGETS)?;

        let mut target_nodes = Vec::with_capacity(cha_entries.len());
        let mut combined_ext = ExtendedEffects::empty();
        let mut cha_key = String::new();
        for entry in cha_entries {
            cha_key.clear();
            cha_key.push_str("cha::");
            cha_key.push_str(&entry.impl_cache_key);
            combined_ext |= entry.summary.extended_effects;
            let nid = if let Some(existing) = self.graph.get_node_by_key(&cha_key) {
                existing
            } else {
                let nid = self.graph.get_or_insert_node(
                    cha_key.as_str(),
                    entry.impl_display_name.as_str(),
                    entry.summary.def_path.as_str(),
                    false,
                );
                let node = self.graph.node_mut(nid);
                node.is_model_derived = true;
                node.local_effects = entry.summary.effects;
                node.local_extended |= entry.summary.extended_effects;
                if !entry.summary.effects.is_allocation_free() {
                    node.local_fact = Some(LocalEffectFact {
                        kind: if entry.summary.effects.may.is_empty()
                            && entry.summary.effects.incomplete
                        {
                            AllocationKind::Unknown
                        } else if entry.summary.call_edges > 0 {
                            AllocationKind::Transitive
                        } else {
                            AllocationKind::Conditional
                        },
                        size: AbstractSize::Unknown,
                        predicate: AbstractPredicate::Unknown,
                        witness_tail: entry.summary.witness_frames.clone(),
                    });
                }
                nid
            };
            if !target_nodes.contains(&nid) {
                target_nodes.push(nid);
            }
        }
        if target_nodes.len() == 1 {
            Some((
                CallTarget::Direct(target_nodes[0]),
                virt_path.to_owned(),
                None,
                AbstractSize::Unknown,
                combined_ext,
            ))
        } else if !target_nodes.is_empty() {
            Some((
                CallTarget::Indirect(target_nodes),
                virt_path.to_owned(),
                None,
                AbstractSize::Unknown,
                combined_ext,
            ))
        } else {
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_resolved_instance(
        &mut self,
        caller_instance: Instance<'tcx>,
        caller_typing_env: TypingEnv<'tcx>,
        callee_inst: Instance<'tcx>,
        resolve_env: TypingEnv<'tcx>,
        callee_is_monomorphic: bool,
        args: &[Spanned<Operand<'tcx>>],
        indirect_facts: &LocalIndirectFacts<'tcx>,
        call_span: Span,
        depth: usize,
        spec_depth: usize,
    ) -> (
        CallTarget,
        String,
        Option<CollectionOp>,
        AbstractSize,
        ExtendedEffects,
    ) {
        let def_path = canonicalize_stdlib_reexport(
            self.tcx,
            callee_inst.def_id(),
            self.tcx.def_path_str(callee_inst.def_id()),
        );
        let ext = classify_extended_effects(
            &def_path,
            self.tcx.is_foreign_item(callee_inst.def_id()),
        );

        if matches!(
            callee_inst.def,
            InstanceKind::Intrinsic(_) | InstanceKind::LlvmIntrinsic(_)
        ) {
            return (
                CallTarget::Unresolved(UnresolvedReason::OpaqueExternal),
                String::new(),
                None,
                AbstractSize::Unknown,
                ext,
            );
        }

        let type_ctx = build_call_type_context(self.tcx, resolve_env, callee_inst);
        let elem_size = match (type_ctx.is_elem_zst, type_ctx.elem_size) {
            (Some(true), _) => AbstractSize::Zero,
            (_, Some(b)) => AbstractSize::from_bytes(b),
            _ => AbstractSize::Unknown,
        };
        let col_op = self
            .models
            .match_stdlib_model(&def_path, &type_ctx)
            .map(|m| m.op);

        // Keep `callee_inst.args` paired with the exact `ParamEnv` its generic/const
        // parameters belong to (`fully_monomorphized` if monomorphic, otherwise `resolve_env`
        // from the caller — never the callee's own ParamEnv which would have mismatched
        // `BoundConst`/param indices!).
        let callee_env = if callee_is_monomorphic {
            TypingEnv::fully_monomorphized()
        } else {
            resolve_env
        };

        // Attempt bounded 1-CFA argument specialization for `&dyn Trait` / `&mut dyn FnMut`
        // / `fn(...)` / `&'static LocalKey<T>` arguments when the callee has inspectable MIR.
        let mut spec_ctx = SpecContext::new();
        let mut next_spec_depth = spec_depth;
        if spec_depth < MAX_SPEC_DEPTH && depth < self.max_call_depth {
            if let InstanceKind::Item(did) = callee_inst.def {
                if self.tcx.is_mir_available(did) && !self.tcx.is_foreign_item(did) {
                    let callee_body = self.tcx.optimized_mir(did);
                    let candidate_spec = build_call_spec_context(
                        self.tcx,
                        caller_instance,
                        caller_typing_env,
                        callee_inst,
                        callee_env,
                        callee_body,
                        args,
                        indirect_facts,
                        call_span,
                    );
                    if !candidate_spec.is_empty() {
                        let base_key = format_instance_key(self.tcx, callee_inst);
                        let full_key = format!(
                            "{base_key}{}",
                            format_spec_suffix(self.tcx, &candidate_spec)
                        );
                        let already_exists = self.graph.get_node_by_key(&full_key).is_some();
                        let count = self.spec_counts.get(&base_key).copied().unwrap_or(0);
                        if already_exists || count < MAX_SPECS_PER_NODE {
                            if !already_exists {
                                self.spec_counts.insert(base_key, count + 1);
                            }
                            spec_ctx = candidate_spec;
                            next_spec_depth = spec_depth + 1;
                        }
                    }
                }
            }
        }

        let is_local = callee_inst.def_id().is_local();
        let callee_node = self.register_instance(callee_inst, resolve_env, is_local, &spec_ctx);
        let display = self.graph.node(callee_node).display_name.clone();

        if !self.graph.node(callee_node).is_model_derived {
            if depth < self.max_call_depth {
                self.enqueue(
                    callee_node,
                    callee_inst,
                    callee_env,
                    depth + 1,
                    spec_ctx,
                    next_spec_depth,
                );
            } else {
                return (
                    CallTarget::Unresolved(UnresolvedReason::RecursionDepthLimit),
                    display,
                    col_op,
                    elem_size,
                    ext,
                );
            }
        }

        (
            CallTarget::Direct(callee_node),
            display,
            col_op,
            elem_size,
            ext,
        )
    }
}

fn peel_refs_and_box<'tcx>(ty: Ty<'tcx>) -> Ty<'tcx> {
    let mut cur = ty.peel_refs();
    while let TyKind::Adt(adt, args) = cur.kind() {
        if adt.is_box() {
            if let Some(inner) = args.types().next() {
                cur = inner.peel_refs();
                continue;
            }
        }
        break;
    }
    cur
}

fn instantiate_ty<'tcx>(
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Option<Ty<'tcx>> {
    instance
        .try_instantiate_mir_and_normalize_erasing_regions(
            tcx,
            typing_env,
            EarlyBinder::bind(tcx, ty),
        )
        .ok()
}

/// Safely query `tcx.layout_of` only when the type contains no generic params,
/// escaping bound vars, inference vars, placeholders, opaque `impl Trait` types,
/// un-normalized aliases, or type errors — preventing `rustc_ty_utils::layout`
/// from emitting a delayed ICE on un-revealed async/RPIT opaque types
/// (e.g. `rmcp::ServerHandler::handle_request::{opaque#0}`).
fn safe_layout_of<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Option<ty::layout::TyAndLayout<'tcx>> {
    use ty::TypeVisitableExt;
    if ty.has_param()
        || ty.has_escaping_bound_vars()
        || ty.has_non_region_infer()
        || ty.has_placeholders()
        || ty.has_opaque_types()
        || ty.has_aliases()
        || ty.references_error()
    {
        return None;
    }
    tcx.layout_of(typing_env.as_query_input(ty)).ok()
}

fn build_call_type_context<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    instance: Instance<'tcx>,
) -> CallTypeContext {
    let mut ctx = CallTypeContext::default();
    let Some(first_ty) = instance.args.types().next() else {
        return ctx;
    };
    ctx.elem_type_name = Some(short_type_name(first_ty));

    if let Some(layout) = safe_layout_of(tcx, typing_env, first_ty) {
        if layout.is_sized() {
            let bytes = layout.size.bytes();
            ctx.elem_size = Some(bytes);
            ctx.is_elem_zst = Some(layout.is_zst());
        }
    }

    ctx
}

fn canonical_cache_key(tcx: TyCtxt<'_>, def_id: DefId) -> String {
    let krate = tcx.crate_name(def_id.krate);
    let path = tcx.def_path(def_id).to_string_no_crate_verbose();
    format!("{krate}{path}")
}

fn format_instance_key<'tcx>(tcx: TyCtxt<'tcx>, instance: Instance<'tcx>) -> String {
    format_def_with_args(tcx, instance.def_id(), instance.args)
}

fn format_def_with_args<'tcx>(
    tcx: TyCtxt<'tcx>,
    def_id: DefId,
    args: GenericArgs<'tcx>,
) -> String {
    if args.is_empty() {
        tcx.def_path_str(def_id)
    } else {
        tcx.def_path_str_with_args(def_id, args)
    }
}

fn has_alloc_free_marker(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    #[allow(deprecated)]
    for attr in tcx.get_all_attrs(def_id) {
        match attr {
            rustc_attr_ir::Attribute::Parsed(rustc_attr_ir::AttributeKind::DocComment {
                comment,
                ..
            }) => {
                let s = comment.as_str();
                if s.contains("@heapguard:alloc_free") || s.contains("heapguard::alloc_free") {
                    return true;
                }
            }
            rustc_attr_ir::Attribute::Parsed(rustc_attr_ir::AttributeKind::Doc(doc)) => {
                if doc
                    .aliases
                    .keys()
                    .any(|sym| matches!(sym.as_str(), "heapguard::alloc_free" | "heapguard:alloc_free"))
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn canonicalize_stdlib_reexport(tcx: TyCtxt<'_>, def_id: DefId, def_path: String) -> String {
    let krate = tcx.crate_name(def_id.krate);
    let k = krate.as_str();
    let needle = match k {
        "core" => "::core::",
        "alloc" => "::alloc::",
        "std" => "::std::",
        _ => return def_path,
    };
    if def_path.starts_with(k) {
        return def_path;
    }
    if def_path.starts_with('<') {
        if let Some(pos) = def_path[1..].find(needle) {
            return format!("<{}", &def_path[1 + pos + 2..]);
        }
    } else if let Some(pos) = def_path.find(needle) {
        return def_path[pos + 2..].to_owned();
    }
    def_path
}

fn strip_global_alloc_suffix(mut s: String) -> String {
    if s.contains(", alloc::alloc::Global") {
        s = s.replace(", alloc::alloc::Global", "");
    }
    if s.contains(", std::alloc::Global") {
        s = s.replace(", std::alloc::Global", "");
    }
    s
}

fn format_display_name<'tcx>(tcx: TyCtxt<'tcx>, instance: Instance<'tcx>) -> String {
    strip_global_alloc_suffix(format_instance_key(tcx, instance))
}

fn short_type_name(ty: Ty<'_>) -> String {
    strip_global_alloc_suffix(format!("{ty}"))
}

fn is_heap_owning_drop_ty<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    match ty.kind() {
        TyKind::Adt(adt_def, args) => {
            let path = heapguard_models::normalize_def_path(&tcx.def_path_str(adt_def.did()));
            if matches!(
                path.as_str(),
                "alloc::vec::Vec"
                    | "alloc::string::String"
                    | "alloc::boxed::Box"
                    | "alloc::sync::Arc"
                    | "alloc::rc::Rc"
                    | "alloc::collections::vec_deque::VecDeque"
                    | "alloc::collections::btree::map::BTreeMap"
                    | "std::collections::hash::map::HashMap"
                    | "std::collections::hash::set::HashSet"
            ) {
                if matches!(path.as_str(), "alloc::vec::Vec" | "alloc::boxed::Box") {
                    if let Some(elem_ty) = args.types().next() {
                        if let Some(layout) =
                            safe_layout_of(tcx, TypingEnv::fully_monomorphized(), elem_ty)
                        {
                            if layout.is_sized() && layout.is_zst() {
                                return false;
                            }
                        }
                    }
                }
                return true;
            }
            false
        }
        _ => false,
    }
}

fn is_known_pure_stdlib<'tcx>(
    tcx: TyCtxt<'tcx>,
    def_id: DefId,
    def_path: &str,
    args: Option<GenericArgs<'tcx>>,
) -> bool {
    // Cold panic/abort helpers and OS synchronization wait/wake primitives do not heap-allocate.
    let krate = tcx.crate_name(def_id.krate);
    if def_path.contains("::panicking::")
        || def_path.starts_with("std::rt::panic")
        || def_path.ends_with("::panic_fmt")
        || def_path.ends_with("::handle_alloc_error")
        || def_path.starts_with("std::sys::sync::")
        || def_path.starts_with("std::sys::pal::")
        || def_path.starts_with("std::sys::io::error::")
        || (matches!(krate.as_str(), "std" | "alloc" | "core")
            && (def_path.contains("::panic_")
                || def_path.ends_with("::assert_failed")
                || def_path.ends_with("::unwrap_failed")
                || def_path.ends_with("::expect_failed")
                || def_path == "std::panic::resume_unwind"))
    {
        return true;
    }

    // `const`-initialized thread-local `EagerStorage<T>` never allocates or registers a
    // destructor when `!mem::needs_drop::<T>()` (guarded by `if const { mem::needs_drop::<T>() }`).
    if krate.as_str() == "std" && def_path.contains("::thread::local_impl::EagerStorage::") {
        if let Some(generic_args) = args {
            if let Some(first_ty) = generic_args.types().next() {
                if !ty::TypeVisitableExt::has_param(&first_ty)
                    && !ty::TypeVisitableExt::has_escaping_bound_vars(&first_ty)
                    && !ty::TypeVisitableExt::has_opaque_types(&first_ty)
                    && !ty::TypeVisitableExt::has_aliases(&first_ty)
                    && !first_ty.needs_drop(tcx, TypingEnv::fully_monomorphized())
                {
                    return true;
                }
            }
        }
    }

    // Pure std::time::Instant / SystemTime / Path slice inspection / Condvar wake / stdio handles
    if krate.as_str() == "std"
        && (def_path.starts_with("std::time::Instant::")
            || def_path.starts_with("<std::time::Instant as ")
            || def_path.starts_with("std::time::SystemTime::")
            || def_path.starts_with("<std::time::SystemTime as ")
            || def_path.starts_with("<std::path::Components")
            || def_path.starts_with("std::path::Components::")
            || def_path.starts_with("<std::path::Display")
            || ((def_path.starts_with("<std::io::Stdout as ")
                || def_path.starts_with("<std::io::Stderr as ")
                || def_path.starts_with("<std::io::Stdin as "))
                && (def_path.ends_with("::as_raw_handle") || def_path.ends_with("::as_raw_fd")))
            || ((def_path.starts_with("<std::fs::File as ")
                || def_path.starts_with("<&std::fs::File as "))
                && def_path.ends_with("::seek"))
            || matches!(
                def_path,
                "std::sync::Condvar::notify_all"
                    | "std::sync::Condvar::notify_one"
                    | "std::sync::condvar::Condvar::notify_all"
                    | "std::sync::condvar::Condvar::notify_one"
                    | "std::thread::sleep"
                    | "std::thread::current"
                    | "std::thread::park_timeout"
                    | "std::thread::available_parallelism"
                    | "std::thread::Thread::name"
                    | "std::sys::thread::windows::Thread::join"
                    | "std::os::windows::io::OwnedHandle::try_clone"
                    | "std::io::stdout"
                    | "std::io::stderr"
                    | "std::io::stdin"
                    | "std::io::stdio::stdout"
                    | "std::io::stdio::stderr"
                    | "std::io::stdio::stdin"
                    | "std::io::Stdout::lock"
                    | "std::io::Stderr::lock"
                    | "std::io::Stdin::lock"
                    | "std::io::stdio::Stdout::lock"
                    | "std::io::stdio::Stderr::lock"
                    | "std::io::stdio::Stdin::lock"
                    | "std::path::compare_components"
                    | "std::path::Components::as_path"
                    | "std::path::PathBuf::pop"
                    | "std::sys::path::windows_prefix::parse_prefix"
                    | "std::process::id"
                    | "std::process::exit"
                    | "std::process::Command::env_clear"
                    | "std::process::Child::wait"
                    | "std::sys::random::hashmap_random_keys"
                    | "std::sys::alloc::windows::get_process_heap"
                    | "std::sys::io::is_terminal::windows::handle_is_console"
                    | "std::fs::File::sync_all"
                    | "std::fs::File::metadata"
                    | "std::fs::File::set_len"
                    | "std::fs::File::set_permissions"
                    | "std::sys::fs::set_permissions"
                    | "std::sys::fs::hard_link"
                    | "std::sys::fs::windows::File::read"
                    | "std::net::TcpListener::set_nonblocking"
                    | "std::net::TcpStream::set_nodelay"
                    | "std::panic::set_backtrace_style"
                    | "std::panic::take_hook"
            ))
    {
        return true;
    }

    if krate.as_str() == "alloc"
        && matches!(
            def_path,
            "alloc::ffi::c_str::CString::_from_vec_unchecked"
                | "alloc::ffi::CString::_from_vec_unchecked"
                | "alloc::ffi::c_str::CString::into_bytes"
                | "alloc::ffi::CString::into_bytes"
                | "alloc::wtf8::Wtf8Buf::into_string"
                | "alloc::raw_vec::handle_error"
        )
    {
        return true;
    }

    // NEVER treat a higher-order combinator as pure when instantiated with a closure, fn item,
    // coroutine, or function pointer — traverse into its MIR so allocations inside the callback
    // (e.g. `opt.map(|x| Box::new(x))`) are soundly discovered!
    if let Some(generic_args) = args {
        let has_callable_arg = generic_args.types().any(|t| {
            matches!(
                t.peel_refs().kind(),
                TyKind::Closure(..)
                    | TyKind::Coroutine(..)
                    | TyKind::CoroutineClosure(..)
                    | TyKind::FnDef(..)
                    | TyKind::FnPtr(..)
            )
        });
        if has_callable_arg {
            return false;
        }
    }

    if krate.as_str() == "std_detect" {
        return true;
    }
    if krate.as_str() == "core" {
        if def_path.contains("::alloc::") {
            return false;
        }
        if def_path.ends_with("::collect") || def_path.ends_with("::from_iter") {
            return false;
        }
        if def_path.ends_with("::clone") || def_path.ends_with("::drop_in_place") {
            return false;
        }
        if def_path.contains("::ops::function::")
            || def_path.ends_with("::fmt::Display::fmt")
            || def_path.ends_with("::fmt::Debug::fmt")
            || def_path.contains("::future::Future::poll")
        {
            return false;
        }
        return true;
    }

    let norm = heapguard_models::normalize_def_path(def_path);
    matches!(
        norm.as_str(),
        "alloc::vec::Vec::len"
            | "alloc::vec::Vec::capacity"
            | "alloc::vec::Vec::is_empty"
            | "alloc::vec::Vec::as_slice"
            | "alloc::vec::Vec::as_mut_slice"
            | "alloc::vec::Vec::as_ptr"
            | "alloc::vec::Vec::as_mut_ptr"
            | "alloc::vec::Vec::deref"
            | "alloc::vec::Vec::deref_mut"
            | "alloc::string::String::len"
            | "alloc::string::String::capacity"
            | "alloc::string::String::is_empty"
            | "alloc::string::String::as_str"
            | "alloc::string::String::as_bytes"
            | "alloc::string::String::deref"
            | "alloc::boxed::Box::deref"
            | "alloc::boxed::Box::deref_mut"
            | "alloc::sync::Arc::deref"
            | "alloc::rc::Rc::deref"
            | "std::path::Components::as_path"
            | "std::io::BufWriter::flush_buf::BufGuard::remaining"
            | "std::hint::black_box"
            | "std::thread::park"
            | "std::thread::yield_now"
            | "std::thread::Thread::unpark"
            | "std::path::Path::new"
            | "std::path::Path::parent"
            | "std::path::Path::file_name"
            | "std::path::Path::file_stem"
            | "std::path::Path::extension"
            | "std::path::Path::as_os_str"
            | "std::path::Path::display"
            | "std::path::Path::is_absolute"
            | "std::path::Path::is_relative"
            | "std::path::Path::has_root"
            | "std::path::Path::components"
            | "std::path::Path::ancestors"
            | "std::path::Path::iter"
            | "std::path::Path::_starts_with"
            | "std::path::Path::_ends_with"
            | "std::path::Path::_strip_prefix"
            | "std::path::PathBuf::as_path"
            | "std::path::PathBuf::deref"
            | "std::ffi::OsStr::to_str"
            | "std::ffi::OsStr::is_empty"
            | "std::ffi::OsStr::len"
            | "std::ffi::OsString::as_os_str"
            | "std::ffi::OsString::deref"
    )
}
