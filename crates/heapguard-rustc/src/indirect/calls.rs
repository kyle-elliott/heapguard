//! The calls of a body in its indirect-call facts: the functions that a call returns or forwards
//! into its destination, and the borrows whose callee writes no other function behind them.

use super::local::FactsBuilder;
use super::{
    CrateIndirectIndex, FnPtrLattice, ForwardingFlags, LocalIndirectFacts, MAX_RETURN_DEPTH,
    MAX_UNSIZE_TARGETS, ParamSpec, Refers, SpecCall, SpecContext, StaticRefs, UnsizeLattice,
    build_call_spec_context, classify_forwarding_call, has_symbolic_values,
    is_const_table_accessor, join_fn_known, join_fn_lattice, join_map_from_key, operand_statics,
};
use crate::identity::expr::condition_expr;
use crate::identity::ids::item_id;
use crate::rustc_util::{
    is_plain_or_deref_place, operand_plain_local, resolve_env, unwrap_closure_shim,
};
use heapguard_analysis::{ArgValue, ConditionExpr, ConditionKind};
use rustc_hash::FxHashSet;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::visit::{PlaceContext, Visitor};
use rustc_middle::mir::{
    self, Location, Mutability, Operand, Place, Rvalue, StatementKind, TerminatorKind,
};
use rustc_middle::ty::{
    self, GenericArgs, Instance, InstanceKind, TyCtxt, TyKind, TypeVisitableExt, TypingEnv,
};
use rustc_span::{Span, Spanned};

impl<'tcx> LocalIndirectFacts<'tcx> {
    /// The functions that a call of `callee` under `callee_env` returns when its arguments hold
    /// the values of `spec`, when its MIR tells them: the value of a condition call that a caller
    /// settles ([`SymbolicReturns`](super::symbolic::SymbolicReturns)).
    pub(crate) fn returned_by(
        tcx: TyCtxt<'tcx>,
        crate_index: &CrateIndirectIndex<'tcx>,
        (callee, callee_env): (Instance<'tcx>, TypingEnv<'tcx>),
        spec: SpecContext<'tcx>,
    ) -> Option<Vec<Instance<'tcx>>> {
        let callee = unwrap_closure_shim(callee);
        let InstanceKind::Item(callee_def) = callee.def else {
            return None;
        };
        if !tcx.is_mir_available(callee_def) || tcx.is_foreign_item(callee_def) {
            return None;
        }
        let callee_body = tcx.optimized_mir(callee_def);
        let returned = crate_index.returned_fns(callee, spec, |spec| {
            Self::compute_at(callee_body, (tcx, callee, callee_env), spec, crate_index, 1)
                .fn_targets
                .remove(&mir::RETURN_PLACE)
                .unwrap_or(FnPtrLattice::Unknown)
        });
        match returned {
            FnPtrLattice::Known(fns) => Some(fns),
            FnPtrLattice::Unknown => None,
        }
    }
}

/// The number of uses of each local, its assignments included. Walks only basic blocks and skips
/// types, constants, regions and source info, which never contain `mir::Local` uses.
struct UseCounts(Vec<u32>);

impl<'tcx> Visitor<'tcx> for UseCounts {
    fn visit_local(&mut self, local: mir::Local, context: PlaceContext, _location: Location) {
        if context.is_use() {
            self.0[local.as_usize()] += 1;
        }
    }

    fn visit_ty(&mut self, _ty: ty::Ty<'tcx>, _context: rustc_middle::mir::visit::TyContext) {}

    fn visit_const_operand(&mut self, _constant: &mir::ConstOperand<'tcx>, _location: Location) {}

    fn visit_region(&mut self, _region: ty::Region<'tcx>, _location: Location) {}

    fn visit_source_info(&mut self, _source_info: &mir::SourceInfo) {}
}

impl<'tcx> FactsBuilder<'_, 'tcx> {
    /// Sets the borrows that keep the functions of what they borrow. A receiver borrow is a
    /// local that holds a borrow whose one use is an argument of a call that writes no other
    /// function behind it ([`Self::keeps_argument_fns`]). In a body under placeholders, a
    /// borrow whose one use is an argument of a condition ([`Self::calls_condition`]) keeps a
    /// value of placeholders too: the caller that settles the condition checks that the
    /// instance which it settles it with writes no function behind it, and leaves the value
    /// unknown otherwise.
    pub(super) fn keep_borrows(&mut self, spec_ctx: &[(usize, ParamSpec<'tcx>)]) {
        // Only bodies with at least one call passing a plain reference/pointer local can have a
        // receiver or condition borrow; skip counting uses on leaf and scalar-only bodies.
        let has_ref_call_arg = self.body.basic_blocks.iter().any(|bb_data| {
            let TerminatorKind::Call { args, .. } = &bb_data.terminator.kind else {
                return false;
            };
            args.iter().any(|arg| {
                operand_plain_local(&arg.node).is_some_and(|local| {
                    matches!(
                        self.body.local_decls[local].ty.kind(),
                        TyKind::Ref(..) | TyKind::RawPtr(..)
                    )
                })
            })
        });
        if !has_ref_call_arg {
            return;
        }
        let mut uses = UseCounts(vec![0; self.body.local_decls.len()]);
        for (bb, bb_data) in self.body.basic_blocks.iter_enumerated() {
            uses.visit_basic_block_data(bb, bb_data);
        }
        self.receivers = self.borrows_of_calls(&uses, Self::keeps_argument_fns);
        if has_symbolic_values(spec_ctx) {
            self.condition_borrows =
                self.borrows_of_calls(&uses, |this, func, _, _| this.calls_condition(func));
        }
    }

    /// The locals that hold a borrow whose one use is argument `index` of a call of `func` with
    /// `args` for which `passes(func, args, index)` holds, with the reborrows of such borrows.
    fn borrows_of_calls(
        &self,
        uses: &UseCounts,
        passes: impl Fn(&Self, &Operand<'tcx>, &[Spanned<Operand<'tcx>>], usize) -> bool,
    ) -> FxHashSet<mir::Local> {
        let mut receivers = FxHashSet::default();
        for bb_data in self.body.basic_blocks.iter() {
            let TerminatorKind::Call { func, args, .. } = &bb_data.terminator.kind else {
                continue;
            };
            for (index, arg) in args.iter().enumerate() {
                let Some(local) = operand_plain_local(&arg.node) else {
                    continue;
                };
                // Only references/pointers can be receiver borrows; check use count before resolving.
                if uses.0[local.as_usize()] == 2
                    && matches!(
                        self.body.local_decls[local].ty.kind(),
                        TyKind::Ref(..) | TyKind::RawPtr(..)
                    )
                    && passes(self, func, args, index)
                {
                    receivers.insert(local);
                }
            }
        }
        if receivers.is_empty() {
            return receivers;
        }
        // `_11 = &mut _6; _10 = &mut (*_11); next(move _10)`: the reborrow of a borrow whose
        // one use it is keeps what that borrow keeps.
        loop {
            let before = receivers.len();
            for bb_data in self.body.basic_blocks.iter() {
                for stmt in &bb_data.statements {
                    if let StatementKind::Assign(assign) = &stmt.kind
                        && let (reborrow, Rvalue::Ref(_, _, src)) = &**assign
                        && reborrow.projection.is_empty()
                        && receivers.contains(&reborrow.local)
                        && matches!(src.projection.as_slice(), [mir::ProjectionElem::Deref])
                        && uses.0[src.local.as_usize()] == 2
                    {
                        receivers.insert(src.local);
                    }
                }
            }
            if receivers.len() == before {
                return receivers;
            }
        }
    }

    /// Whether the call of `func` writes no function behind its argument `index`, a borrow: the
    /// receiver of a standard accessor (`Iterator::next` of a slice iterator), which moves within
    /// the memory that it reads, the pointer of `<fn(..) as FnMut>::call_mut`, which only calls
    /// it, an argument whose functions a safe generic callee sees only as values of its type
    /// parameters (the `&mut self.predicate` that `Filter::next` passes to `find`,
    /// [`CrateIndirectIndex::keeps_parametric_argument`]), or a closure, whose captures only its
    /// own body writes, while no other argument holds a closure of its type to put in its place
    /// (`mem::swap`).
    fn keeps_argument_fns(
        &self,
        func: &Operand<'tcx>,
        args: &[Spanned<Operand<'tcx>>],
        index: usize,
    ) -> bool {
        let tcx = self.tcx;
        let arg_ty = self.operand_ty(&args[index].node);
        let borrowed = arg_ty.peel_refs();
        if matches!(borrowed.kind(), TyKind::Closure(..)) {
            return args.iter().enumerate().all(|(other, arg)| {
                other == index
                    || !self
                        .operand_ty(&arg.node)
                        .walk()
                        .any(|t| t == borrowed.into())
            });
        }
        // Only a mutable borrow of a function pointer can have another function written behind
        // it: a shared one that the callee could write through (`&Cell<fn()>`) stays forgotten.
        let parametric = matches!(
            arg_ty.kind(),
            TyKind::Ref(_, pointee, Mutability::Mut) | TyKind::RawPtr(pointee, Mutability::Mut)
                if self.may_hold_fn_ptr(*pointee)
        );
        if index > 0 && !parametric {
            return false;
        }
        let Some((def_id, fn_args)) = self.fn_def(func) else {
            return false;
        };
        let Some(callee) = self.resolve(def_id, fn_args) else {
            return false;
        };
        if index == 0
            && (is_const_table_accessor(tcx, callee)
                || matches!(callee.def, InstanceKind::Shim(ty::ShimKind::FnPtr(_, self_ty)) if self_ty.is_fn_ptr()))
        {
            return true;
        }
        parametric
            && self
                .crate_index
                .keeps_parametric_argument(tcx, self.typing_env, callee, index)
    }

    /// Whether `func` is a trait method of type parameters that no instance resolves: a
    /// condition of the body.
    pub(super) fn calls_condition(&self, func: &Operand<'tcx>) -> bool {
        self.fn_def(func).is_some_and(|(def_id, fn_args)| {
            fn_args.has_param()
                && self.tcx.trait_of_assoc(def_id).is_some()
                && self.resolve(def_id, fn_args).is_none()
        })
    }

    /// The facts of the destination of a call: `const` table fn-ptr provenances,
    /// `AtomicPtr`/`OnceLock` static loads, `Formatter::new` unsized writers, and the functions
    /// that the callee returns.
    pub(super) fn call(
        &mut self,
        func: &Operand<'tcx>,
        args: &[Spanned<Operand<'tcx>>],
        destination: &Place<'tcx>,
        call_span: Span,
    ) {
        if !destination.projection.is_empty() {
            // The call writes into the memory of the local.
            self.forget_fns(destination.local);
            return;
        }
        let dest = destination.local;
        StaticRefs::refer_other(&mut self.facts.static_refs, dest);
        let (propagated_fn, propagated_unsize) = self.forward_call(func, args, dest, call_span);
        if !propagated_fn {
            match self.returned_fns(func, args, dest, call_span) {
                Some(returned) => join_fn_lattice(
                    &mut self.facts.fn_targets,
                    dest,
                    &returned,
                    self.facts.max_fn_targets,
                ),
                None => self.forget_fns(dest),
            }
        }
        if !propagated_unsize {
            self.facts.unsize_types.insert(dest, UnsizeLattice::Unknown);
        }
    }

    /// The functions of the value that the call of `func` returns into `dest`: those of the
    /// return place of the callee's body, specialized for the known functions of `args`.
    fn returned_fns(
        &self,
        func: &Operand<'tcx>,
        args: &[Spanned<Operand<'tcx>>],
        dest: mir::Local,
        call_span: Span,
    ) -> Option<FnPtrLattice<'tcx>> {
        let tcx = self.tcx;
        if self.depth >= MAX_RETURN_DEPTH
            || !self.may_hold_fn_ptr(self.instantiate(self.body.local_decls[dest].ty))
        {
            return None;
        }
        let (def_id, fn_args) = self.fn_def(func)?;
        let Some(callee) = self.resolve(def_id, fn_args) else {
            return self.symbolic_return(def_id, fn_args, args, call_span);
        };
        let callee = unwrap_closure_shim(callee);
        let InstanceKind::Item(callee_def) = callee.def else {
            return None;
        };
        if !tcx.is_mir_available(callee_def) || tcx.is_foreign_item(callee_def) {
            return None;
        }
        let (callee_env, _) = resolve_env(callee.args, self.typing_env);
        let callee_body = tcx.optimized_mir(callee_def);
        let spec = build_call_spec_context(
            tcx,
            &SpecCall {
                caller_instance: self.caller_instance,
                caller_env: self.typing_env,
                callee_inst: callee,
                callee_env,
                callee_body,
                args,
                facts: &self.facts,
                index: self.crate_index,
                call_span,
            },
        );
        Some(self.crate_index.returned_fns(callee, spec, |spec| {
            LocalIndirectFacts::compute_at(
                callee_body,
                (tcx, callee, callee_env),
                spec,
                self.crate_index,
                self.depth + 1,
            )
            .fn_targets
            .remove(&mir::RETURN_PLACE)
            .unwrap_or(FnPtrLattice::Unknown)
        }))
    }

    /// The value that the call of the trait method `def_id` with `fn_args`, which no instance
    /// resolves (a condition), returns, when the call passes placeholders: a placeholder of that
    /// value ([`SymbolicReturns`](super::symbolic::SymbolicReturns)), which a caller that settles
    /// the condition computes from the instance that it settles it with. An argument that holds
    /// more than one placeholder, or another function, gives no value of its own.
    fn symbolic_return(
        &self,
        def_id: DefId,
        fn_args: GenericArgs<'tcx>,
        args: &[Spanned<Operand<'tcx>>],
        call_span: Span,
    ) -> Option<FnPtrLattice<'tcx>> {
        let tcx = self.tcx;
        if tcx.trait_of_assoc(def_id).is_none() || !fn_args.has_param() {
            return None;
        }
        let returns = &self.crate_index.symbolic_returns;
        let mut depth = 0;
        let mut values = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            if let FnPtrLattice::Known(fns) = self.operand_fns(&arg.node, call_span)
                && let [inst] = fns.as_slice()
                && let Some((value, made_by)) = returns.value_expr(*inst)
            {
                depth = depth.max(made_by + 1);
                values.push(ArgValue {
                    param: u32::try_from(index + 1).ok()?,
                    value,
                });
            }
        }
        if values.is_empty() {
            return None;
        }
        let kind = ConditionKind::TraitMethod(item_id(tcx, def_id));
        let expr = condition_expr(tcx, kind, fn_args).ok()?;
        let method = Instance::new_raw(def_id, fn_args);
        let placeholder = returns.placeholder(method, ConditionExpr { values, ..expr }, depth)?;
        Some(FnPtrLattice::Known(vec![placeholder]))
    }

    /// Forwards the facts of the first argument of `func` to `dest`; returns whether the call
    /// forwarded function pointers and `dyn` types.
    fn forward_call(
        &mut self,
        func: &Operand<'tcx>,
        args: &[Spanned<Operand<'tcx>>],
        dest: mir::Local,
        call_span: Span,
    ) -> (bool, bool) {
        let Some(receiver) = args.first().map(|arg| &arg.node) else {
            return (false, false);
        };
        let ForwardingFlags {
            static_cell_load,
            const_table_fn,
            unsize_forward,
        } = classify_forwarding_call(
            self.tcx,
            func,
            || self.operand_ty(receiver),
            || {
                self.fn_def(func)
                    .and_then(|(def_id, fn_args)| self.resolve(def_id, fn_args))
            },
        );
        if !(static_cell_load || const_table_fn || unsize_forward) {
            return (false, false);
        }

        let max_fns = self.facts.max_fn_targets;
        let mut propagated_fn = false;
        let mut propagated_unsize = false;

        // 1. The reads of a cell (`StaticCellOp`) that a closed `static` is, or one of several.
        if static_cell_load
            && let Some(statics) = operand_statics(
                self.tcx,
                (self.caller_instance, self.typing_env),
                receiver,
                &self.facts.static_refs,
                call_span,
                Refers::Only,
            )
        {
            propagated_fn = true;
            for &sdid in statics.as_slice() {
                let Some(sfns) = self.crate_index.get_static_fns(self.tcx, sdid) else {
                    propagated_fn = false;
                    break;
                };
                join_fn_known(&mut self.facts.fn_targets, dest, &sfns, max_fns);
            }
        }
        // 2. Slice/array/Option iterators, accessors & `transmute`
        if !propagated_fn && const_table_fn {
            match receiver {
                Operand::Copy(p) | Operand::Move(p) => {
                    if self.facts.get_fn_targets(p).is_some() {
                        join_map_from_key(&mut self.facts.fn_targets, dest, p.local, max_fns, true);
                        propagated_fn = true;
                    }
                }
                Operand::Constant(c) => {
                    if let Some(fns) = self.const_facts(c.const_, call_span).known_fns() {
                        join_fn_known(&mut self.facts.fn_targets, dest, fns, max_fns);
                        propagated_fn = true;
                    }
                }
                Operand::RuntimeChecks(_) => {}
            }
        }
        // 3. `Formatter::new`, `Option::unwrap` / `expect` / `as_ref` / `as_deref` / `deref` /
        //    `Arc::clone` / `Rc::clone` forwarding `dyn` concrete receiver types
        if unsize_forward
            && let Operand::Copy(src) | Operand::Move(src) = receiver
            && is_plain_or_deref_place(src)
            && join_map_from_key(
                &mut self.facts.unsize_types,
                dest,
                src.local,
                MAX_UNSIZE_TARGETS,
                true,
            )
        {
            propagated_unsize = true;
        }
        (propagated_fn, propagated_unsize)
    }
}
