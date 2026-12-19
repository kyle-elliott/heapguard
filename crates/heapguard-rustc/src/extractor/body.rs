//! The walk of one body: an edge for each call and heap-owning drop, the refinements of
//! collection calls, and the call sites that `--assume-alloc-free` trusts.

use super::drops::{DropDestructors, collect_custom_destructors};
use super::facts::{CompanionCall, CompanionCallee, is_heap_owning_drop_ty};
use super::formatting::{
    deferred_formatting_calls, fmt_write_writer_calls, writes_formatter_writer,
};
use super::resolve::{CallSite, CompanionJoin, Resolved};
use super::{MirExtractor, WorkItem};
use crate::assume::{CalleeNames, Site};
use crate::cold::cold_call_blocks;
use crate::identity::NameSource;
use crate::identity::ids;
use crate::indirect::LocalIndirectFacts;
use crate::mir_lower::{
    MirBlockCall, compute_must_execute_blocks, local_const_str_len, local_debug_name,
    lower_mir_to_cfg, operand_const_u64,
};
use crate::rustc_util::{
    canonical_def_key, instantiate_ty, is_concrete_monomorphic, operand_plain_local,
};
use crate::span::{project_to_user_span, to_source_span};
use heapguard_analysis::{
    CallTarget, EdgeId, FrameName, LocalEffectFact, NameId, NodeId, RefinedCallEffect, SourceSpan,
    WitnessFrame, capacity_refinement, interpret_cfg,
};
use heapguard_models::{
    AbstractPredicate, AbstractSize, AllocationKind, CollectionOp, EffectSummary, ExtendedEffects,
    HeapEffects, UnresolvedReason,
};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def_id::LocalDefId;
use rustc_middle::mir::{self, BasicBlock, Body, Operand, Rvalue, StatementKind, TerminatorKind};
use rustc_middle::ty::{InstanceKind, Ty, TyKind};
use rustc_span::{Span, Spanned};
use std::rc::Rc;

/// The companion calls of a modeled call that join in full when abstract interpretation proves
/// the buffer operation of the call allocation-free, and otherwise with their unknowns only.
struct DeferredCompanion<'a, 'tcx> {
    edge_id: EdgeId,
    companions: Vec<CompanionCall<'tcx>>,
    args: &'a [Spanned<Operand<'tcx>>],
    raw_span: Span,
    source_span: SourceSpan,
    is_cold: bool,
    is_unwind: bool,
}

/// Per-edge metadata shared by `walk_call`, `emit_companions`, `walk_custom_drop`, and `walk_drop`.
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors the independent boolean flags stored on `CallEdge`"
)]
#[derive(Clone, Copy)]
struct EdgeFlags {
    is_drop: bool,
    is_unwind: bool,
    always_executed: bool,
    is_cold: bool,
    unknowns_only: bool,
    extended: ExtendedEffects,
}

impl EdgeFlags {
    /// The flags of a call that is no drop, joins in full, and has no auxiliary effects of its
    /// own.
    const fn call(is_unwind: bool, always_executed: bool, is_cold: bool) -> Self {
        Self {
            is_drop: false,
            is_unwind,
            always_executed,
            is_cold,
            unknowns_only: false,
            extended: ExtendedEffects::empty(),
        }
    }
}

/// The facts of the body under walk that each terminator reads.
struct BodyWalk<'a, 'tcx> {
    item: &'a WorkItem<'tcx>,
    body: &'a Body<'tcx>,
    facts: LocalIndirectFacts<'tcx>,
    /// The local function whose diagnostics the edges carry, when this is its root instance.
    local_owner: Option<LocalDefId>,
    /// The blocks that run on every normal path from the entry.
    must_exec_blocks: FxHashSet<BasicBlock>,
    /// For each block, whether its call runs only on the way to a panic or an `Err` return.
    cold_calls: Vec<bool>,
    /// The collection calls of the body, for the interpreter.
    block_calls: FxHashMap<BasicBlock, MirBlockCall>,
    /// The edges of the calls that a site rule trusts, with the rule.
    assumed: Vec<(EdgeId, String)>,
    /// The companions that join in full if abstract interpretation proves the buffer call free.
    deferred_companions: Vec<DeferredCompanion<'a, 'tcx>>,
}

impl<'tcx> MirExtractor<'_, 'tcx> {
    /// Walks the body of `item`.
    pub(super) fn analyze_instance(&mut self, item: &WorkItem<'tcx>) {
        if self.graph.node(item.node_id).is_model_derived {
            return;
        }
        let Some(body) = self.body_of(item) else {
            return;
        };
        self.graph.node_mut(item.node_id).has_body = true;

        let def_id = item.instance.def_id();
        // Only the root instance of a local function carries diagnostic spans; its demand-driven
        // specializations report their effects at the caller's call site.
        let local_owner = def_id
            .as_local()
            .filter(|owner| self.local_nodes.get(owner) == Some(&item.node_id));
        let mut walk = BodyWalk {
            item,
            body,
            // Const/static fn tables, `LocalKey` provenances, `ReifyFnPointer`, local unsizing
            // coercions, and 1-CFA parameter specializations.
            facts: LocalIndirectFacts::compute(
                body,
                self.tcx,
                item.instance,
                item.typing_env,
                &item.spec_ctx,
                &self.indirect_index,
            ),
            local_owner,
            must_exec_blocks: compute_must_execute_blocks(body),
            cold_calls: cold_call_blocks(self.tcx, body),
            block_calls: FxHashMap::default(),
            assumed: Vec::new(),
            deferred_companions: Vec::new(),
        };

        for (bb, bb_data) in body.basic_blocks.iter_enumerated() {
            if !bb_data.is_cleanup {
                for stmt in &bb_data.statements {
                    if let StatementKind::Assign(assign) = &stmt.kind {
                        self.walk_formatting(&walk, bb, &assign.1, stmt.source_info.span);
                    }
                }
            }
            let term = &bb_data.terminator;
            match &term.kind {
                TerminatorKind::Call { func, args, .. }
                | TerminatorKind::TailCall { func, args, .. } => {
                    self.walk_call(&mut walk, bb, func, args, term.source_info.span);
                }
                TerminatorKind::Drop { place, .. } if !bb_data.is_cleanup => {
                    let place_ty = place.ty(walk.body, self.tcx).ty;
                    if let Some(inst_ty) =
                        instantiate_ty(self.tcx, item.instance, item.typing_env, place_ty)
                    {
                        self.walk_custom_drop(&mut walk, bb, inst_ty, term.source_info.span);
                        if self.include_drops
                            && let Some(edge_id) =
                                self.walk_drop(&walk, bb, inst_ty, term.source_info.span)
                        {
                            walk.block_calls.insert(bb, MirBlockCall::Drop { edge_id });
                        }
                    }
                }
                _ => {}
            }
        }

        // The CFG-based abstract interpretation of the collection calls of local bodies. A body
        // without one has no buffer state that could refine a drop or an unknown mutator.
        let has_collection_call = walk
            .block_calls
            .values()
            .any(|call| matches!(call, MirBlockCall::Collection { .. }));
        if walk.local_owner.is_some() && has_collection_call {
            let cfg = lower_mir_to_cfg(self.tcx, item.typing_env, body, &walk.block_calls);
            for (edge_id, refined) in interpret_cfg(&cfg).refinements {
                self.graph.edge_mut(edge_id).refined_effect = Some(refined);
            }
        }
        // The closure / element `Clone` calls of a buffer operation (`Vec::resize`, `resize_with`,
        // `extend_from_slice`) join in full when abstract interpretation proved the operation
        // allocation-free; otherwise its allocation stands for theirs, and their unknowns join.
        let deferred = std::mem::take(&mut walk.deferred_companions);
        for entry in deferred {
            let proven_free = matches!(
                self.graph.edge(entry.edge_id).refined_effect,
                Some(RefinedCallEffect::ProvenAllocationFree { .. })
            );
            self.emit_companions(
                &walk,
                &entry.companions,
                entry.args,
                entry.raw_span,
                &entry.source_span,
                EdgeFlags {
                    unknowns_only: !proven_free,
                    ..EdgeFlags::call(entry.is_unwind, false, entry.is_cold)
                },
            );
        }
        // The user's trust overrides the interpreter.
        for (edge_id, rule) in walk.assumed {
            self.graph.edge_mut(edge_id).refined_effect =
                Some(RefinedCallEffect::ProvenAllocationFree {
                    reason: format!("assumed allocation-free (`{rule}`)"),
                });
        }
    }

    /// The body of `item`, or none for a function without MIR, which this call marks unknown.
    fn body_of(&mut self, item: &WorkItem<'tcx>) -> Option<&'tcx Body<'tcx>> {
        let body = match item.instance.def {
            InstanceKind::Item(id) => self
                .tcx
                .is_mir_available(id)
                .then(|| self.tcx.optimized_mir(id)),
            InstanceKind::Virtual(..) => {
                self.graph.node_mut(item.node_id).local_effects = EffectSummary::unknown();
                return None;
            }
            InstanceKind::Intrinsic(_) | InstanceKind::LlvmIntrinsic(_) => return None,
            InstanceKind::Shim(_) => {
                // `tcx.instance_mir` synthesizes shim MIR (e.g. `build_drop_shim`) under the
                // shim's own `ParamEnv`, which ICEs if the instance carries polymorphic type or
                // const parameters (e.g. `drop_in_place<[T; N]>` in `rkyv`).
                is_concrete_monomorphic(item.instance)
                    .then(|| self.tcx.instance_mir(item.instance.def))
            }
        };
        if body.is_none() {
            let node = self.graph.node_mut(item.node_id);
            node.has_body = false;
            node.local_effects = EffectSummary::unknown();
        }
        body
    }

    /// Whether every callee of `target` is marked cold.
    fn target_is_cold(&self, target: &CallTarget) -> bool {
        match target {
            CallTarget::Direct(node) => self.graph.node(*node).is_cold,
            CallTarget::Indirect(nodes) => nodes.iter().all(|node| self.graph.node(*node).is_cold),
            CallTarget::Unresolved(_) => false,
        }
    }

    /// Records a call or drop edge in the call graph along with its coldness, post-dominance,
    /// auxiliary effects, and local diagnostic span/owner anchors.
    fn record_edge(
        &mut self,
        walk: &BodyWalk<'_, 'tcx>,
        target: CallTarget,
        source_span: SourceSpan,
        raw_span: Span,
        name: NameId,
        flags: EdgeFlags,
    ) -> EdgeId {
        let callee_name = match target {
            CallTarget::Unresolved(reason) => FrameName::Unresolved(name, reason),
            CallTarget::Direct(_) | CallTarget::Indirect(_) => FrameName::Fn(name),
        };
        let edge_id = self.graph.add_edge(
            walk.item.node_id,
            target,
            source_span,
            callee_name,
            flags.is_drop,
            flags.is_unwind,
        );
        let edge = self.graph.edge_mut(edge_id);
        edge.always_executed = flags.always_executed;
        edge.extended_effects |= flags.extended;
        edge.is_cold = flags.is_cold;
        edge.unknowns_only = flags.unknowns_only;
        if let Some(owner) = walk.local_owner {
            self.edge_spans
                .insert(edge_id, project_to_user_span(raw_span));
            self.edge_owners.insert(edge_id, owner);
        }
        edge_id
    }

    /// Merges auxiliary effects of an omitted (allocation-free) call into its caller node.
    fn merge_omitted_extended(&mut self, node_id: NodeId, extended: ExtendedEffects) {
        if !extended.is_empty() {
            self.graph.node_mut(node_id).local_extended |= extended;
        }
    }

    /// The edge of the call of `func` in block `bb`.
    fn walk_call<'a>(
        &mut self,
        walk: &mut BodyWalk<'a, 'tcx>,
        bb: BasicBlock,
        func: &Operand<'tcx>,
        args: &'a [Spanned<Operand<'tcx>>],
        raw_span: Span,
    ) {
        if writes_formatter_writer(self.tcx, walk.body, func, args) {
            return;
        }
        if let Some(writes) = fmt_write_writer_calls(self.tcx, walk.body, &walk.facts, func, args) {
            self.emit_companions(
                walk,
                &writes,
                args,
                raw_span,
                &to_source_span(self.tcx, raw_span),
                EdgeFlags::call(
                    walk.body.basic_blocks[bb].is_cleanup,
                    false,
                    walk.cold_calls[bb.as_usize()],
                ),
            );
            self.note_unknown_mutator(walk, bb, args);
            return;
        }
        let item = walk.item;
        let site = CallSite {
            caller: item.instance,
            typing_env: item.typing_env,
            args,
            facts: &walk.facts,
            span: raw_span,
            depth: item.depth,
            spec_depth: item.spec_depth,
        };
        let resolved = self.resolve_call_target(&site, walk.body, func);
        let Some(name) = resolved.name else {
            self.merge_omitted_extended(item.node_id, resolved.extended);
            return;
        };

        let is_unwind = walk.body.basic_blocks[bb].is_cleanup;
        let is_cold = walk.cold_calls[bb.as_usize()] || self.target_is_cold(&resolved.target);
        let source_span = to_source_span(self.tcx, raw_span);
        let assumed_by = self.site_rule(walk, &resolved, &source_span, raw_span);
        let Resolved {
            target,
            name: _,
            op,
            elem_size,
            extended,
            companions,
            companion_join,
        } = resolved;
        let companion_span =
            (assumed_by.is_none() && !companions.is_empty()).then(|| source_span.clone());
        let companion_flags = EdgeFlags::call(is_unwind, false, is_cold);
        // Companions that join in full go first: of two sites of one span with the same priority,
        // the first is reported, and the companion shows the work that the allocation of the
        // model stands for (the clone of the payload of `Arc::make_mut`).
        if let Some(comp_span) = &companion_span
            && companion_join == CompanionJoin::Full
        {
            self.emit_companions(
                walk,
                &companions,
                args,
                raw_span,
                comp_span,
                companion_flags,
            );
        }
        let edge_id = self.record_edge(
            walk,
            target,
            source_span,
            raw_span,
            name,
            EdgeFlags {
                extended,
                ..EdgeFlags::call(
                    is_unwind,
                    !is_unwind && walk.must_exec_blocks.contains(&bb),
                    is_cold,
                )
            },
        );
        if let Some(rule) = assumed_by {
            walk.assumed.push((edge_id, rule));
        }
        if let Some(comp_span) = companion_span {
            match companion_join {
                CompanionJoin::Full => {}
                CompanionJoin::UnknownsOnly => self.emit_companions(
                    walk,
                    &companions,
                    args,
                    raw_span,
                    &comp_span,
                    EdgeFlags {
                        unknowns_only: true,
                        ..companion_flags
                    },
                ),
                CompanionJoin::FullIfProvenFree => {
                    walk.deferred_companions.push(DeferredCompanion {
                        edge_id,
                        companions,
                        args,
                        raw_span,
                        source_span: comp_span,
                        is_cold,
                        is_unwind,
                    });
                }
            }
        }

        if let Some(op) = op {
            walk.block_calls.insert(
                bb,
                MirBlockCall::Collection {
                    edge_id,
                    op,
                    elem_size: elem_size.clone(),
                },
            );
            if let Some(refined) = self.refine_capacity_call(walk, op, &elem_size, args) {
                self.graph.edge_mut(edge_id).refined_effect = Some(refined);
            }
        } else {
            self.note_unknown_mutator(walk, bb, args);
        }
    }

    /// Marks the call with `args` in block `bb` of a local body, which the interpreter does not
    /// model, as a mutator of what it takes by `&mut`: the interpreter forgets what it changes.
    fn note_unknown_mutator(
        &self,
        walk: &mut BodyWalk<'_, 'tcx>,
        bb: BasicBlock,
        args: &[Spanned<Operand<'tcx>>],
    ) {
        if walk.local_owner.is_some()
            && args.iter().any(|a| {
                matches!(
                    a.node.ty(walk.body, self.tcx).kind(),
                    TyKind::Ref(_, _, mir::Mutability::Mut)
                )
            })
        {
            walk.block_calls.insert(bb, MirBlockCall::UnknownMutator);
        }
    }

    /// The edges of the calls that `rvalue` in block `bb` sets up for the formatting machinery of
    /// `core::fmt` ([`deferred_formatting_calls`]): they may run wherever the value goes.
    fn walk_formatting(
        &mut self,
        walk: &BodyWalk<'_, 'tcx>,
        bb: BasicBlock,
        rvalue: &Rvalue<'tcx>,
        raw_span: Span,
    ) {
        let item = walk.item;
        let Some((calls, receiver)) =
            deferred_formatting_calls(self.tcx, item.instance, item.typing_env, walk.body, rvalue)
        else {
            return;
        };
        let receiver = receiver.map(|operand| Spanned {
            node: operand.clone(),
            span: raw_span,
        });
        self.emit_companions(
            walk,
            &calls,
            receiver.as_slice(),
            raw_span,
            &to_source_span(self.tcx, raw_span),
            EdgeFlags::call(false, false, walk.cold_calls[bb.as_usize()]),
        );
    }

    /// Resolves and attaches companion callback/iterator/clone edges for a modeled call, with
    /// the cold/unwind flags of the outer call and how they join it (`flags`).
    fn emit_companions(
        &mut self,
        walk: &BodyWalk<'_, 'tcx>,
        companions: &[CompanionCall<'tcx>],
        outer_args: &[Spanned<Operand<'tcx>>],
        raw_span: Span,
        source_span: &SourceSpan,
        flags: EdgeFlags,
    ) {
        let item = walk.item;
        for comp in companions {
            let comp_args = comp
                .receiver_arg
                .and_then(|idx| outer_args.get(idx))
                .map_or(&[][..], std::slice::from_ref);
            let comp_site = CallSite {
                caller: item.instance,
                typing_env: item.typing_env,
                args: comp_args,
                facts: &walk.facts,
                span: raw_span,
                depth: item.depth + 1,
                spec_depth: item.spec_depth,
            };
            let resolved = match comp.callee {
                CompanionCallee::Item(def_id, args) => {
                    self.resolve_fn_def(&comp_site, def_id, args)
                }
                CompanionCallee::LazyStaticInit(init_ty) => {
                    self.resolve_lazy_static_init(&comp_site, init_ty)
                }
                CompanionCallee::FnPointer(fn_ty) => {
                    let [fn_ptr] = comp_args else {
                        continue;
                    };
                    let ptr_site = CallSite {
                        args: &[],
                        ..comp_site
                    };
                    self.resolve_fn_pointer(&ptr_site, &fn_ptr.node, fn_ty)
                }
            };
            let Some(name) = resolved.name else {
                self.merge_omitted_extended(item.node_id, resolved.extended);
                continue;
            };
            let is_cold = flags.is_cold || self.target_is_cold(&resolved.target);
            self.record_edge(
                walk,
                resolved.target,
                source_span.clone(),
                raw_span,
                name,
                EdgeFlags {
                    is_unwind: flags.is_unwind || comp.unwind_only,
                    is_cold,
                    extended: resolved.extended,
                    ..flags
                },
            );
        }
    }

    /// The site rule of `--assume-alloc-free` that trusts the call of `resolved`.
    fn site_rule(
        &self,
        walk: &BodyWalk<'_, 'tcx>,
        resolved: &Resolved<'tcx>,
        source_span: &SourceSpan,
        raw_span: Span,
    ) -> Option<String> {
        if !self.assume.has_site_rules() {
            return None;
        }
        let caller = self.graph.node(walk.item.node_id);
        let lines = if self.assume.has_line_rules() {
            let hi = project_to_user_span(raw_span).hi();
            let last = self.tcx.sess.source_map().lookup_char_pos(hi).line;
            (
                source_span.line,
                u32::try_from(last).unwrap_or(source_span.line),
            )
        } else {
            (source_span.line, source_span.line)
        };
        let caller_path = self.names.def_path(walk.item.instance.def_id());
        let caller_display = self.name_text(caller.name);
        let site = Site {
            caller_path: &caller_path,
            caller_display: &caller_display,
            file: &source_span.file,
            lines,
        };
        let display = resolved
            .name
            .map_or_else(Rc::default, |name| self.name_text(name));
        let by_display = CalleeNames {
            def_path: &display,
            cache_key: "",
            display: &display,
            link_symbol: None,
        };
        let rule = match &resolved.target {
            CallTarget::Direct(node) => {
                let target = self.graph.node(*node);
                let target_display = self.name_text(target.name);
                // A node of an instance is named by its function; another (an impl of the
                // closed-world index) by its name alone.
                let (def_path, cache_key) = match self.name_source(target.name) {
                    Some(NameSource::Instance(instance)) => (
                        self.names.def_path(instance.def_id()),
                        canonical_def_key(self.tcx, instance.def_id()),
                    ),
                    _ => (target_display.as_ref().to_owned(), String::new()),
                };
                let names = CalleeNames {
                    def_path: &def_path,
                    cache_key: &cache_key,
                    display: &target_display,
                    link_symbol: None,
                };
                self.assume.site_rule(&names, &site).or_else(|| {
                    (target_display != display)
                        .then(|| self.assume.site_rule(&by_display, &site))
                        .flatten()
                })
            }
            CallTarget::Indirect(_) | CallTarget::Unresolved(_) => {
                self.assume.site_rule(&by_display, &site)
            }
        };
        rule.map(str::to_owned)
    }

    /// The refinement of a constructor with a capacity (`Vec::with_capacity`, `vec![x; n]`) or
    /// an empty string literal (`String::from("")`, `"".to_owned()`, `"".to_string()`).
    fn refine_capacity_call(
        &self,
        walk: &BodyWalk<'_, 'tcx>,
        op: CollectionOp,
        elem_size: &AbstractSize,
        args: &[Spanned<Operand<'tcx>>],
    ) -> Option<RefinedCallEffect> {
        if matches!(op, CollectionOp::StringClone | CollectionOp::ToString) {
            let arg = &args.first()?.node;
            if local_const_str_len(self.tcx, walk.item.typing_env, walk.body, arg) == Some(0) {
                return Some(RefinedCallEffect::ProvenAllocationFree {
                    reason: "empty string literal".into(),
                });
            }
            return None;
        }
        let arg_idx = op.capacity_arg_index()?;
        let arg = &args.get(arg_idx)?.node;
        let capacity = operand_const_u64(self.tcx, walk.item.typing_env, arg);
        if let Some(refined) = capacity_refinement(elem_size, capacity) {
            return Some(refined);
        }
        // A symbolic size when the capacity comes from a named parameter.
        let param_local = operand_plain_local(arg)?;
        let param_name = local_debug_name(walk.body, param_local)?;
        let size = match elem_size {
            AbstractSize::Exact(1) => AbstractSize::Symbolic(format!("{param_name} bytes")),
            AbstractSize::Exact(b) => AbstractSize::Symbolic(format!("{param_name} * {b} bytes")),
            AbstractSize::Symbolic(s) => AbstractSize::Symbolic(format!("{param_name} * {s}")),
            AbstractSize::Unknown => AbstractSize::Unknown,
            AbstractSize::Zero | AbstractSize::Interval { .. } => {
                AbstractSize::Symbolic(param_name)
            }
        };
        Some(RefinedCallEffect::ConditionalAllocation {
            size,
            predicate: AbstractPredicate::NonZeroCapacity,
            detail: None,
        })
    }

    /// Edges for non-stdlib `Drop::drop` implementations reached by dropping `inst_ty`, so
    /// allocations inside custom destructors are reported even when `include_drops` is false,
    /// and the unknown of the destructor of a type parameter that `inst_ty` owns.
    fn walk_custom_drop(
        &mut self,
        walk: &mut BodyWalk<'_, 'tcx>,
        bb: BasicBlock,
        inst_ty: Ty<'tcx>,
        raw_span: Span,
    ) {
        let item = walk.item;
        let DropDestructors {
            custom: dtors,
            type_param,
        } = collect_custom_destructors(self.tcx, item.typing_env, inst_ty);
        if dtors.is_empty() && type_param.is_none() {
            return;
        }
        let source_span = to_source_span(self.tcx, raw_span);
        let site = CallSite {
            caller: item.instance,
            typing_env: item.typing_env,
            args: &[],
            facts: &walk.facts,
            span: raw_span,
            depth: item.depth,
            spec_depth: item.spec_depth,
        };
        for (dtor_def_id, dtor_args, definite) in dtors {
            let resolved = self.resolve_fn_def(&site, dtor_def_id, dtor_args);
            let Some(name) = resolved.name else {
                self.merge_omitted_extended(item.node_id, resolved.extended);
                continue;
            };
            let is_cold = walk.cold_calls[bb.as_usize()] || self.target_is_cold(&resolved.target);
            let assumed_by = self.site_rule(walk, &resolved, &source_span, raw_span);
            let edge_id = self.record_edge(
                walk,
                resolved.target,
                source_span.clone(),
                raw_span,
                name,
                EdgeFlags {
                    extended: resolved.extended,
                    ..EdgeFlags::call(
                        false,
                        definite && walk.must_exec_blocks.contains(&bb),
                        is_cold,
                    )
                },
            );
            if let Some(rule) = assumed_by {
                walk.assumed.push((edge_id, rule));
            }
        }
        // The drop glue of a type parameter, which only an instance knows: a call through the
        // type parameters.
        if let Some((param_ty, definite)) = type_param {
            let name = self.intern(NameSource::DropOf(param_ty));
            let resolved = Resolved::unresolved(
                UnresolvedReason::TypeParameterDrop,
                name,
                ExtendedEffects::empty(),
            );
            let assumed_by = self.site_rule(walk, &resolved, &source_span, raw_span);
            let edge_id = self.record_edge(
                walk,
                resolved.target,
                source_span,
                raw_span,
                name,
                EdgeFlags::call(
                    false,
                    definite && walk.must_exec_blocks.contains(&bb),
                    walk.cold_calls[bb.as_usize()],
                ),
            );
            if let Some(rule) = assumed_by {
                walk.assumed.push((edge_id, rule));
            }
        }
    }

    /// The edge of the drop of `inst_ty` when its type owns heap memory.
    fn walk_drop(
        &mut self,
        walk: &BodyWalk<'_, 'tcx>,
        bb: BasicBlock,
        inst_ty: Ty<'tcx>,
        raw_span: Span,
    ) -> Option<EdgeId> {
        if !inst_ty.needs_drop(self.tcx, walk.item.typing_env)
            || !is_heap_owning_drop_ty(self.tcx, walk.item.typing_env, inst_ty)
        {
            return None;
        }
        let id = ids::drop_glue(self.tcx, inst_ty);
        let drop_node = if let Some(node) = self.graph.node_of(id) {
            node
        } else {
            let name = self.intern(NameSource::DropInPlace(inst_ty));
            self.graph.get_or_insert_node(id, name, None, false)
        };
        let deallocate = FrameName::Fn(self.graph.names.intern_static("allocator::deallocate"));
        let drop_name = self.intern(NameSource::DropOf(inst_ty));
        let node = self.graph.node_mut(drop_node);
        if !node.is_model_derived {
            node.is_model_derived = true;
            node.local_effects = EffectSummary::definite(HeapEffects::DEALLOCATE);
            node.local_fact = Some(LocalEffectFact {
                kind: AllocationKind::Deallocation,
                size: AbstractSize::Unknown,
                predicate: AbstractPredicate::Always,
                head_span: None,
                witness_tail: vec![WitnessFrame::named(deallocate)],
            });
        }
        Some(self.record_edge(
            walk,
            CallTarget::Direct(drop_node),
            to_source_span(self.tcx, raw_span),
            raw_span,
            drop_name,
            EdgeFlags {
                is_drop: true,
                ..EdgeFlags::call(
                    false,
                    walk.must_exec_blocks.contains(&bb),
                    walk.cold_calls[bb.as_usize()],
                )
            },
        ))
    }
}
