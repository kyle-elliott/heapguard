//! The walk of one body: an edge for each call and heap-owning drop, the refinements of
//! collection calls, and the call sites that `--assume-alloc-free` trusts.

use super::facts::{
    CompanionCall, collect_custom_destructors, instantiate_ty, is_heap_owning_drop_ty,
};
use super::resolve::{CallSite, Resolved};
use super::{MirExtractor, WorkItem};
use crate::assume::{CalleeNames, Site};
use crate::cold::cold_call_blocks;
use crate::indirect::LocalIndirectFacts;
use crate::mir_lower::{
    MirCollectionCallInfo, compute_must_execute_blocks, local_debug_name, lower_mir_to_cfg,
    operand_const_str_len, operand_const_u64,
};
use crate::span::{project_to_user_span, to_source_span};
use heapguard_analysis::{
    CallTarget, EdgeId, LocalEffectFact, RefinedCallEffect, SourceSpan, interpret_cfg,
};
use heapguard_models::{
    AbstractPredicate, AbstractSize, AllocationKind, CollectionOp, EffectSummary, HeapEffects,
};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def_id::LocalDefId;
use rustc_middle::mir::{self, BasicBlock, Body, Operand, Place, TerminatorKind};
use rustc_middle::ty::{InstanceKind, TyKind};
use rustc_span::{Span, Spanned};

/// Companion callbacks deferred until abstract interpretation proves a modeled call's own
/// buffer operation allocation-free.
struct DeferredCompanion<'a, 'tcx> {
    edge_id: EdgeId,
    companions: Vec<CompanionCall<'tcx>>,
    args: &'a [Spanned<Operand<'tcx>>],
    raw_span: Span,
    source_span: SourceSpan,
    is_cold: bool,
    is_unwind: bool,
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
    block_calls: FxHashMap<BasicBlock, MirCollectionCallInfo>,
    /// The edges of the calls that a site rule trusts, with the rule.
    assumed: Vec<(EdgeId, String)>,
    /// Callbacks/clones to attach if abstract interpretation proves the buffer call free.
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
            let term = &bb_data.terminator;
            match &term.kind {
                TerminatorKind::Call { func, args, .. }
                | TerminatorKind::TailCall { func, args, .. } => {
                    self.walk_call(&mut walk, bb, func, args, term.source_info.span);
                }
                TerminatorKind::Drop { place, .. } if !bb_data.is_cleanup => {
                    self.walk_custom_drop(&mut walk, bb, place, term.source_info.span);
                    if self.include_drops {
                        self.walk_drop(&walk, place, term.source_info.span);
                    }
                }
                _ => {}
            }
        }

        // The CFG-based abstract interpretation of the collection calls of local bodies.
        if walk.local_owner.is_some() && !walk.block_calls.is_empty() {
            let cfg = lower_mir_to_cfg(self.tcx, item.typing_env, body, &walk.block_calls);
            for (edge_id, refined) in interpret_cfg(&cfg).refinements {
                self.graph.edge_mut(edge_id).refined_effect = Some(refined);
            }
        }
        // When abstract interpretation proved a buffer operation (`Vec::resize`, `resize_with`,
        // `extend_from_slice`) allocation-free, still check its closure / element `Clone` calls.
        let deferred = std::mem::take(&mut walk.deferred_companions);
        for entry in deferred {
            if matches!(
                self.graph.edge(entry.edge_id).refined_effect,
                Some(RefinedCallEffect::ProvenAllocationFree { .. })
            ) {
                self.emit_companions(
                    &walk,
                    &entry.companions,
                    entry.args,
                    entry.raw_span,
                    &entry.source_span,
                    entry.is_cold,
                    entry.is_unwind,
                );
            }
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
            InstanceKind::Intrinsic(_) | InstanceKind::LlvmIntrinsic(_) => {
                let node = self.graph.node_mut(item.node_id);
                node.is_model_derived = true;
                node.local_effects = EffectSummary::bottom();
                return None;
            }
            InstanceKind::Shim(_) => Some(self.tcx.instance_mir(item.instance.def)),
        };
        if body.is_none() {
            let node = self.graph.node_mut(item.node_id);
            node.has_body = false;
            node.local_effects = EffectSummary::unknown();
        }
        body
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
        if resolved.display.is_empty() {
            if !resolved.extended.is_empty() {
                self.graph.node_mut(item.node_id).local_extended |= resolved.extended;
            }
            return;
        }

        let is_unwind = walk.body.basic_blocks[bb].is_cleanup;
        let is_cold = walk.cold_calls[bb.as_usize()]
            || match &resolved.target {
                CallTarget::Direct(node) => self.graph.node(*node).is_cold,
                CallTarget::Indirect(nodes) => {
                    nodes.iter().all(|node| self.graph.node(*node).is_cold)
                }
                CallTarget::Unresolved(_) => false,
            };
        let source_span = to_source_span(self.tcx, raw_span);
        let assumed_by = self.site_rule(walk, &resolved, &source_span, raw_span);
        let Resolved {
            target,
            display,
            op,
            elem_size,
            extended,
            immediate_companions,
            deferred_companions,
        } = resolved;
        let has_companions = assumed_by.is_none()
            && (!immediate_companions.is_empty() || !deferred_companions.is_empty());
        let companion_span = has_companions.then(|| source_span.clone());
        let edge_id =
            self.graph
                .add_edge(item.node_id, target, source_span, display, false, is_unwind);
        let edge = self.graph.edge_mut(edge_id);
        edge.always_executed = !is_unwind && walk.must_exec_blocks.contains(&bb);
        edge.extended_effects |= extended;
        edge.is_cold = is_cold;
        if let Some(rule) = assumed_by {
            walk.assumed.push((edge_id, rule));
        }
        if let Some(owner) = walk.local_owner {
            self.edge_spans
                .insert(edge_id, project_to_user_span(raw_span));
            self.edge_owners.insert(edge_id, owner);
        }
        if let Some(comp_span) = companion_span {
            if !immediate_companions.is_empty() {
                self.emit_companions(
                    walk,
                    &immediate_companions,
                    args,
                    raw_span,
                    &comp_span,
                    is_cold,
                    is_unwind,
                );
            }
            if !deferred_companions.is_empty() {
                walk.deferred_companions.push(DeferredCompanion {
                    edge_id,
                    companions: deferred_companions,
                    args,
                    raw_span,
                    source_span: comp_span,
                    is_cold,
                    is_unwind,
                });
            }
        }

        if let Some(op) = op {
            walk.block_calls.insert(
                bb,
                MirCollectionCallInfo {
                    edge_id,
                    op,
                    elem_size: elem_size.clone(),
                    is_unknown_mutator: false,
                    return_vec_state: None,
                },
            );
            if let Some(refined) = self.refine_capacity_call(walk, op, &elem_size, args) {
                self.graph.edge_mut(edge_id).refined_effect = Some(refined);
            }
        } else if walk.local_owner.is_some()
            && args.iter().any(|a| {
                matches!(
                    a.node.ty(walk.body, self.tcx).kind(),
                    TyKind::Ref(_, _, mir::Mutability::Mut)
                )
            })
        {
            // An unknown call that takes `&mut`: the interpreter forgets what it changes.
            walk.block_calls.insert(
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

    /// Resolves and attaches companion callback/iterator/clone edges for a modeled call.
    #[expect(
        clippy::too_many_arguments,
        reason = "the caller already holds the resolved span and cold/unwind flags of the outer call"
    )]
    fn emit_companions(
        &mut self,
        walk: &BodyWalk<'_, 'tcx>,
        companions: &[CompanionCall<'tcx>],
        outer_args: &[Spanned<Operand<'tcx>>],
        raw_span: Span,
        source_span: &SourceSpan,
        is_cold: bool,
        is_unwind: bool,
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
            let resolved = self.resolve_fn_def(&comp_site, comp.def_id, comp.args);
            if resolved.display.is_empty() {
                if !resolved.extended.is_empty() {
                    self.graph.node_mut(item.node_id).local_extended |= resolved.extended;
                }
                continue;
            }
            let comp_cold = is_cold
                || match &resolved.target {
                    CallTarget::Direct(node) => self.graph.node(*node).is_cold,
                    CallTarget::Indirect(nodes) => {
                        nodes.iter().all(|node| self.graph.node(*node).is_cold)
                    }
                    CallTarget::Unresolved(_) => false,
                };
            let edge_id = self.graph.add_edge(
                item.node_id,
                resolved.target,
                source_span.clone(),
                resolved.display,
                false,
                is_unwind,
            );
            let edge = self.graph.edge_mut(edge_id);
            edge.always_executed = false;
            edge.extended_effects |= resolved.extended;
            edge.is_cold = comp_cold;
            if let Some(owner) = walk.local_owner {
                self.edge_spans
                    .insert(edge_id, project_to_user_span(raw_span));
                self.edge_owners.insert(edge_id, owner);
            }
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
        let site = Site {
            caller_path: &caller.def_path,
            caller_display: &caller.display_name,
            file: &source_span.file,
            lines,
        };
        let by_display = CalleeNames {
            def_path: &resolved.display,
            cache_key: "",
            display: &resolved.display,
            link_symbol: None,
        };
        let rule = match &resolved.target {
            CallTarget::Direct(node) => {
                let target = self.graph.node(*node);
                let names = CalleeNames {
                    def_path: &target.def_path,
                    cache_key: &target.cache_key,
                    display: &target.display_name,
                    link_symbol: None,
                };
                self.assume
                    .site_rule(&names, &site)
                    .or_else(|| self.assume.site_rule(&by_display, &site))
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
            if self.arg_const_str_len(walk, arg) == Some(0) {
                return Some(RefinedCallEffect::ProvenAllocationFree {
                    reason: "empty string literal".into(),
                });
            }
            return None;
        }
        if !matches!(
            op,
            CollectionOp::VecWithCapacity
                | CollectionOp::StringWithCapacity
                | CollectionOp::VecDequeWithCapacity
                | CollectionOp::VecFromElem
        ) {
            return None;
        }
        let arg_idx = usize::from(op == CollectionOp::VecFromElem);
        let arg = &args.get(arg_idx)?.node;
        if let Some(const_n) = operand_const_u64(self.tcx, walk.item.typing_env, arg) {
            return Some(if const_n == 0 || *elem_size == AbstractSize::Zero {
                RefinedCallEffect::ProvenAllocationFree {
                    reason: "zero capacity or ZST".into(),
                }
            } else {
                RefinedCallEffect::DefiniteAllocation {
                    size: elem_size.mul_const(const_n),
                    predicate: AbstractPredicate::Always,
                }
            });
        }
        // A symbolic size when the capacity comes from a named parameter.
        let (Operand::Copy(p) | Operand::Move(p)) = arg else {
            return None;
        };
        if !p.projection.is_empty() {
            return None;
        }
        let param_name = local_debug_name(walk.body, p.local)?;
        let size = match elem_size {
            AbstractSize::Exact(1) => AbstractSize::Symbolic(format!("{param_name} bytes")),
            AbstractSize::Exact(b) => AbstractSize::Symbolic(format!("{param_name} * {b} bytes")),
            AbstractSize::Symbolic(s) => AbstractSize::Symbolic(format!("{param_name} * {s}")),
            _ => AbstractSize::Symbolic(param_name),
        };
        Some(RefinedCallEffect::ConditionalAllocation {
            size,
            predicate: AbstractPredicate::NonZeroCapacity,
            detail: None,
        })
    }

    /// The exact byte length of a constant `&str` argument, following single-assignment local
    /// temporaries and reborrows (`"".to_owned()`).
    fn arg_const_str_len(&self, walk: &BodyWalk<'_, 'tcx>, arg: &Operand<'tcx>) -> Option<u64> {
        if let Some(len) = operand_const_str_len(self.tcx, walk.item.typing_env, arg) {
            return Some(len);
        }
        let (Operand::Copy(p) | Operand::Move(p)) = arg else {
            return None;
        };
        if !p.projection.is_empty() {
            return None;
        }
        let mut cur = p.local;
        for _ in 0..4 {
            let mut single_rhs = None;
            let mut count = 0usize;
            for bb_data in walk.body.basic_blocks.iter() {
                for stmt in &bb_data.statements {
                    if let mir::StatementKind::Assign(assign) = &stmt.kind
                        && assign.0.local == cur
                        && assign.0.projection.is_empty()
                    {
                        count += 1;
                        single_rhs = Some(&assign.1);
                    }
                }
            }
            if count != 1 {
                return None;
            }
            match single_rhs? {
                mir::Rvalue::Use(op, _) => {
                    if let Some(len) = operand_const_str_len(self.tcx, walk.item.typing_env, op) {
                        return Some(len);
                    }
                    let (Operand::Copy(src) | Operand::Move(src)) = op else {
                        return None;
                    };
                    if !src.projection.is_empty() || src.local == cur {
                        return None;
                    }
                    cur = src.local;
                }
                mir::Rvalue::Ref(_, _, src)
                    if src.projection.is_empty()
                        || matches!(src.projection.as_slice(), [mir::ProjectionElem::Deref]) =>
                {
                    if src.local == cur {
                        return None;
                    }
                    cur = src.local;
                }
                _ => return None,
            }
        }
        None
    }

    /// Edges for non-stdlib `Drop::drop` implementations reached by dropping `place`, so
    /// allocations inside custom destructors are reported even when `include_drops` is false.
    fn walk_custom_drop(
        &mut self,
        walk: &mut BodyWalk<'_, 'tcx>,
        bb: BasicBlock,
        place: &Place<'tcx>,
        raw_span: Span,
    ) {
        let item = walk.item;
        let place_ty = place.ty(walk.body, self.tcx).ty;
        let Some(inst_ty) = instantiate_ty(self.tcx, item.instance, item.typing_env, place_ty)
        else {
            return;
        };
        let dtors = collect_custom_destructors(self.tcx, item.typing_env, inst_ty);
        if dtors.is_empty() {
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
            if resolved.display.is_empty() {
                if !resolved.extended.is_empty() {
                    self.graph.node_mut(item.node_id).local_extended |= resolved.extended;
                }
                continue;
            }
            let is_cold = walk.cold_calls[bb.as_usize()]
                || match &resolved.target {
                    CallTarget::Direct(node) => self.graph.node(*node).is_cold,
                    CallTarget::Indirect(nodes) => {
                        nodes.iter().all(|node| self.graph.node(*node).is_cold)
                    }
                    CallTarget::Unresolved(_) => false,
                };
            let assumed_by = self.site_rule(walk, &resolved, &source_span, raw_span);
            let edge_id = self.graph.add_edge(
                item.node_id,
                resolved.target,
                source_span.clone(),
                resolved.display,
                false,
                false,
            );
            let edge = self.graph.edge_mut(edge_id);
            edge.always_executed = definite && walk.must_exec_blocks.contains(&bb);
            edge.extended_effects |= resolved.extended;
            edge.is_cold = is_cold;
            if let Some(rule) = assumed_by {
                walk.assumed.push((edge_id, rule));
            }
            if let Some(owner) = walk.local_owner {
                self.edge_spans
                    .insert(edge_id, project_to_user_span(raw_span));
                self.edge_owners.insert(edge_id, owner);
            }
        }
    }

    /// The edge of the drop of `place` when its type owns heap memory.
    fn walk_drop(&mut self, walk: &BodyWalk<'_, 'tcx>, place: &Place<'tcx>, raw_span: Span) {
        let item = walk.item;
        let place_ty = place.ty(walk.body, self.tcx).ty;
        let Some(inst_ty) = instantiate_ty(self.tcx, item.instance, item.typing_env, place_ty)
        else {
            return;
        };
        if !inst_ty.needs_drop(self.tcx, item.typing_env)
            || !is_heap_owning_drop_ty(self.tcx, inst_ty)
        {
            return;
        }
        let type_name = self.names.ty(inst_ty);
        let drop_node = self.graph.get_or_insert_node(
            format!("drop_in_place::<{inst_ty}>"),
            format!("drop_in_place<{type_name}>"),
            "core::ptr::drop_in_place",
            false,
        );
        let node = self.graph.node_mut(drop_node);
        node.is_model_derived = true;
        node.local_effects = EffectSummary::definite(HeapEffects::DEALLOCATE);
        node.local_fact = Some(LocalEffectFact {
            kind: AllocationKind::Deallocation,
            size: AbstractSize::Unknown,
            predicate: AbstractPredicate::Always,
            witness_tail: vec!["allocator::deallocate".into()],
        });
        let edge_id = self.graph.add_edge(
            item.node_id,
            CallTarget::Direct(drop_node),
            to_source_span(self.tcx, raw_span),
            format!("drop({type_name})"),
            true,
            false,
        );
        if let Some(owner) = walk.local_owner {
            self.edge_spans
                .insert(edge_id, project_to_user_span(raw_span));
            self.edge_owners.insert(edge_id, owner);
        }
    }
}
