//! The indirect-call facts of one body: the function pointers and the concrete types behind
//! `dyn` values that each local holds.
//!
//! The functions of a local are those of every value that it holds and of the memory that
//! those values reach. They stay known while nothing else can write that memory: a mutable
//! borrow of a local, or a shared borrow of interior mutability, forgets the functions of the
//! local, and so does a cast that makes a function pointer of a value that holds none.

use super::{
    CrateIndirectIndex, FnPtrLattice, ForwardingFlags, MAX_RETURN_DEPTH, MAX_UNSIZE_TARGETS,
    ParamSpec, Refers, SpecCall, StaticRefs, UnsizeLattice, build_call_spec_context,
    classify_forwarding_call, extract_const_provenance_facts, extract_static_def_id,
    is_const_table_accessor, join_fn_known, join_fn_lattice, join_map_from_key,
    join_unsize_coercion, join_unsize_known, join_unsize_known_slice, operand_statics,
    place_field_target, placeholder_argument, reified_fns,
};
use crate::rustc_util::{
    instantiate_ty, is_formatter_adt, is_plain_or_deref_place, operand_plain_local, resolve_env,
    unwrap_closure_shim,
};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def_id::DefId;
use rustc_middle::mir::visit::{PlaceContext, Visitor};
use rustc_middle::mir::{
    self, AggregateKind, Body, Location, Mutability, Operand, Place, Rvalue, StatementKind,
    TerminatorKind,
};
use rustc_middle::ty::{self, GenericArgs, Instance, InstanceKind, Ty, TyCtxt, TyKind, TypingEnv};
use rustc_span::{Span, Spanned, sym};

/// Per-body local dataflow facts for indirect `fn_ptr` resolution and `&dyn Trait` devirtualization.
#[derive(Debug)]
pub(crate) struct LocalIndirectFacts<'tcx> {
    /// The functions that each local may point to.
    pub(crate) fn_targets: FxHashMap<mir::Local, FnPtrLattice<'tcx>>,
    /// The concrete types behind the `dyn` value of each local.
    pub(crate) unsize_types: FxHashMap<mir::Local, UnsizeLattice<'tcx>>,
    /// The statics that each local may refer to.
    pub(crate) static_refs: FxHashMap<mir::Local, StaticRefs>,
    /// The operands of each tuple local, for closure calls.
    pub(crate) tuple_args: FxHashMap<mir::Local, Vec<Operand<'tcx>>>,
    /// The number of functions that one local may point to.
    pub(crate) max_fn_targets: usize,
}

/// The state of [`LocalIndirectFacts::compute`].
struct FactsBuilder<'a, 'tcx> {
    body: &'a Body<'tcx>,
    tcx: TyCtxt<'tcx>,
    caller_instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    crate_index: &'a CrateIndirectIndex<'tcx>,
    /// How many calls returned into this body: [`MAX_RETURN_DEPTH`] reads no more returns.
    depth: usize,
    /// The mutable borrows that only a call that cannot change their functions receives.
    receivers: FxHashSet<mir::Local>,
    facts: LocalIndirectFacts<'tcx>,
}

impl<'tcx> LocalIndirectFacts<'tcx> {
    /// No facts: those of the calls of a node without MIR, a settled summary or a shim.
    pub(crate) fn none() -> Self {
        Self {
            fn_targets: FxHashMap::default(),
            unsize_types: FxHashMap::default(),
            static_refs: FxHashMap::default(),
            tuple_args: FxHashMap::default(),
            max_fn_targets: 0,
        }
    }

    /// Run a sound 2-pass forward dataflow analysis over `body` seeded with `spec_ctx` and
    /// crate-wide closed static/field flow facts.
    pub(crate) fn compute(
        body: &Body<'tcx>,
        tcx: TyCtxt<'tcx>,
        caller_instance: Instance<'tcx>,
        typing_env: TypingEnv<'tcx>,
        spec_ctx: &[(usize, ParamSpec<'tcx>)],
        crate_index: &CrateIndirectIndex<'tcx>,
    ) -> Self {
        Self::compute_at(
            body,
            (tcx, caller_instance, typing_env),
            spec_ctx,
            crate_index,
            0,
        )
    }

    /// [`Self::compute`] for a body that `depth` calls return into.
    fn compute_at(
        body: &Body<'tcx>,
        (tcx, caller_instance, typing_env): (TyCtxt<'tcx>, Instance<'tcx>, TypingEnv<'tcx>),
        spec_ctx: &[(usize, ParamSpec<'tcx>)],
        crate_index: &CrateIndirectIndex<'tcx>,
        depth: usize,
    ) -> Self {
        let mut builder = FactsBuilder {
            body,
            tcx,
            caller_instance,
            typing_env,
            crate_index,
            depth,
            receivers: FxHashSet::default(),
            facts: Self {
                fn_targets: FxHashMap::default(),
                unsize_types: FxHashMap::default(),
                static_refs: FxHashMap::default(),
                tuple_args: FxHashMap::default(),
                max_fn_targets: crate_index.max_fn_targets(),
            },
        };
        builder.receivers = builder.receiver_borrows();
        builder.seed_params(spec_ctx);

        // Two passes in reverse-postorder propagate through loop-carried iterators
        // (e.g., `for descriptor in &DESCRIPTORS`).
        for _pass in 0..2 {
            for (_, bb_data) in mir::traversal::reverse_postorder(body) {
                if bb_data.is_cleanup {
                    continue;
                }
                for stmt in &bb_data.statements {
                    if let StatementKind::Assign(assign) = &stmt.kind {
                        let (place, rvalue) = &**assign;
                        builder.assign(place, rvalue, stmt.source_info.span);
                    }
                }
                if let TerminatorKind::Call {
                    func,
                    args,
                    destination,
                    ..
                } = &bb_data.terminator.kind
                {
                    builder.call(func, args, destination, bb_data.terminator.source_info.span);
                }
            }
        }
        builder.facts
    }

    /// Look up known single concrete unsized type for a local (for 1-CFA specialization).
    pub(crate) fn get_unsize(&self, local: mir::Local) -> Option<Ty<'tcx>> {
        match self.unsize_types.get(&local) {
            Some(UnsizeLattice::Known(tys)) if tys.len() == 1 => Some(tys[0]),
            _ => None,
        }
    }

    /// Look up known closed set of concrete unsized types for a local (supports both single-type
    /// 1-CFA/local unsizing and multi-type private struct fields).
    pub(crate) fn get_unsize_set(&self, local: mir::Local) -> Option<&[Ty<'tcx>]> {
        self.unsize_types.get(&local).and_then(UnsizeLattice::known)
    }

    /// The concrete unsized types of `place`, only when `place` is a plain local or `*local`
    /// (preventing field projections from inheriting a parent wrapper's `dyn` type).
    pub(super) fn place_unsize(&self, place: &Place<'tcx>) -> Option<&UnsizeLattice<'tcx>> {
        is_plain_or_deref_place(place)
            .then(|| self.unsize_types.get(&place.local))
            .flatten()
    }

    /// Look up known closed set of concrete callable instances for a place (local or projected field).
    pub(crate) fn get_fn_targets(&self, place: &Place<'tcx>) -> Option<&[Instance<'tcx>]> {
        self.fn_targets
            .get(&place.local)
            .and_then(FnPtrLattice::known)
    }
}

/// The number of uses of each local, its assignments included.
struct UseCounts(Vec<u32>);

impl Visitor<'_> for UseCounts {
    fn visit_local(&mut self, local: mir::Local, context: PlaceContext, _location: Location) {
        if context.is_use() {
            self.0[local.as_usize()] += 1;
        }
    }
}

impl<'tcx> FactsBuilder<'_, 'tcx> {
    /// The locals that hold a mutable borrow whose one use is an argument of a call that writes
    /// no other function behind it: the receiver of a standard accessor (`Iterator::next` of a
    /// slice iterator), which moves within the memory that it reads, the pointer of
    /// `<fn(..) as FnMut>::call_mut`, which only calls it, an argument whose functions a safe
    /// generic callee sees only as values of its type parameters (the `&mut self.predicate`
    /// that `Filter::next` passes to `find`, [`CrateIndirectIndex::keeps_parametric_argument`]),
    /// or a closure, whose captures only its own body writes, while no other argument holds a
    /// closure of its type to put in its place (`mem::swap`).
    fn receiver_borrows(&self) -> FxHashSet<mir::Local> {
        let mut uses = UseCounts(vec![0; self.body.local_decls.len()]);
        uses.visit_body(self.body);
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
                    && self.keeps_argument_fns(func, args, index)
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

    /// Whether the call of `func` writes no function behind its argument `index`, a borrow.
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

    /// The function item that `func` names, instantiated for the caller.
    fn fn_def(&self, func: &Operand<'tcx>) -> Option<(DefId, GenericArgs<'tcx>)> {
        let Operand::Constant(c) = func else {
            return None;
        };
        match *self.instantiate(c.const_.ty()).kind() {
            TyKind::FnDef(def_id, args) => Some((def_id, args.skip_binder())),
            _ => None,
        }
    }

    /// The instance that a call of `def_id` with `args` runs.
    fn resolve(&self, def_id: DefId, args: GenericArgs<'tcx>) -> Option<Instance<'tcx>> {
        let (env, _) = resolve_env(args, self.typing_env);
        Instance::try_resolve(self.tcx, env, def_id, args)
            .ok()
            .flatten()
    }

    /// `ty`, instantiated for the caller.
    fn instantiate(&self, ty: Ty<'tcx>) -> Ty<'tcx> {
        instantiate_ty(self.tcx, self.caller_instance, self.typing_env, ty).unwrap_or(ty)
    }

    /// Specialized parameters take their specialization; the other parameters are unknown.
    fn seed_params(&mut self, spec_ctx: &[(usize, ParamSpec<'tcx>)]) {
        for param_idx in 1..=self.body.arg_count {
            self.forget(mir::Local::from_usize(param_idx));
        }
        for (param_idx, spec) in spec_ctx {
            let local = mir::Local::from_usize(*param_idx);
            match spec {
                ParamSpec::UnsizeConcrete(ty) => {
                    self.facts
                        .unsize_types
                        .insert(local, UnsizeLattice::Known(vec![*ty]));
                }
                ParamSpec::ConstFns(fns) => {
                    self.facts
                        .fn_targets
                        .insert(local, FnPtrLattice::Known(fns.clone()));
                }
            }
        }
    }

    /// Nothing is known of the function pointers and `dyn` values of `local`.
    fn forget(&mut self, local: mir::Local) {
        self.forget_fns(local);
        self.facts
            .unsize_types
            .insert(local, UnsizeLattice::Unknown);
    }

    fn forget_fns(&mut self, local: mir::Local) {
        self.facts.fn_targets.insert(local, FnPtrLattice::Unknown);
    }

    /// The type of `op`, instantiated for the caller.
    fn operand_ty(&self, op: &Operand<'tcx>) -> Ty<'tcx> {
        self.instantiate(op.ty(self.body, self.tcx))
    }

    /// Whether a value of `ty` may hold a function pointer.
    fn may_hold_fn_ptr(&self, ty: Ty<'tcx>) -> bool {
        self.crate_index
            .may_hold_fn_ptr(self.tcx, self.typing_env, ty)
    }

    /// The facts of the constant `c`.
    fn const_facts(&self, c: mir::Const<'tcx>, span: Span) -> super::ConstProvenanceFacts<'tcx> {
        extract_const_provenance_facts(
            self.tcx,
            self.caller_instance,
            self.typing_env,
            c,
            span,
            self.facts.max_fn_targets,
        )
    }

    /// `local` takes the function pointers of the constant `c` (none for `None` or a null
    /// pointer); the one type of its vtables, when it has one.
    fn fns_of_const(
        &mut self,
        local: mir::Local,
        c: mir::Const<'tcx>,
        span: Span,
    ) -> Option<Ty<'tcx>> {
        let facts = self.const_facts(c, span);
        let vtable = facts.known_vtable();
        let lattice = facts.into_lattice();
        join_fn_lattice(
            &mut self.facts.fn_targets,
            local,
            &lattice,
            self.facts.max_fn_targets,
        );
        vtable
    }

    /// `local` takes the function pointers of `src`.
    fn fns_of_local(&mut self, local: mir::Local, src: mir::Local) {
        if !join_map_from_key(
            &mut self.facts.fn_targets,
            local,
            src,
            self.facts.max_fn_targets,
            false,
        ) {
            self.forget_fns(local);
        }
    }

    /// The functions that the value of `op` may point to.
    fn operand_fns(&self, op: &Operand<'tcx>, span: Span) -> FnPtrLattice<'tcx> {
        match op {
            Operand::Copy(p) | Operand::Move(p) => self
                .facts
                .fn_targets
                .get(&p.local)
                .cloned()
                .unwrap_or(FnPtrLattice::Unknown),
            Operand::Constant(c) => self.const_facts(c.const_, span).into_lattice(),
            Operand::RuntimeChecks(_) => FnPtrLattice::Unknown,
        }
    }

    /// The facts after `place = rvalue`.
    fn assign(&mut self, place: &Place<'tcx>, rvalue: &Rvalue<'tcx>, span: Span) {
        if !place.projection.is_empty() {
            // Mutating a field of a local invalidates any immutable-const-table assumption.
            self.forget_fns(place.local);
            return;
        }
        let local = place.local;
        match rvalue {
            Rvalue::Cast(
                mir::CastKind::PointerCoercion(
                    ty::adjustment::PointerCoercion::ReifyFnPointer(_)
                    | ty::adjustment::PointerCoercion::ClosureFnPointer(_),
                    _,
                ),
                op,
                _,
            ) => {
                let inst_ty = self.operand_ty(op);
                if let Some(fns) = reified_fns(
                    self.tcx,
                    self.typing_env,
                    inst_ty,
                    self.crate_index.keeps_type_parameter_methods(),
                ) {
                    join_fn_known(
                        &mut self.facts.fn_targets,
                        local,
                        fns.as_slice(),
                        self.facts.max_fn_targets,
                    );
                } else {
                    self.forget_fns(local);
                }
                self.facts
                    .unsize_types
                    .insert(local, UnsizeLattice::Unknown);
            }
            Rvalue::Cast(
                mir::CastKind::FnPtrToPtr
                | mir::CastKind::PtrToPtr
                | mir::CastKind::Transmute
                | mir::CastKind::PointerExposeProvenance,
                op,
                target_ty,
            ) => {
                // A function pointer made of a value whose type holds none (an integer, a
                // `*mut ()`) may be any function, unless the value is one of known functions
                // (`f as *mut ()` stored in an `AtomicPtr`).
                if self.may_hold_fn_ptr(self.instantiate(*target_ty))
                    && !self.may_hold_fn_ptr(self.operand_ty(op))
                    && self.operand_fns(op, span).known().is_none()
                {
                    self.forget(local);
                    StaticRefs::refer_other(&mut self.facts.static_refs, local);
                } else {
                    self.pointer_cast(local, op, span);
                }
            }
            Rvalue::Cast(
                mir::CastKind::PointerCoercion(ty::adjustment::PointerCoercion::Unsize, _),
                op,
                target_ty,
            ) => self.unsize_cast(local, op, *target_ty, span),
            Rvalue::Use(Operand::Constant(c), _) => {
                self.refer_const(local, c.const_, span);
                match self.fns_of_const(local, c.const_, span) {
                    Some(vtable_ty) => {
                        join_unsize_known(&mut self.facts.unsize_types, local, vtable_ty);
                    }
                    None => {
                        self.facts
                            .unsize_types
                            .insert(local, UnsizeLattice::Unknown);
                    }
                }
            }
            Rvalue::Ref(_, kind, src) => self.borrow(local, kind.mutability(), src),
            Rvalue::RawPtr(kind, src) => self.borrow(local, kind.to_mutbl_lossy(), src),
            Rvalue::Use(Operand::Copy(src) | Operand::Move(src), _) | Rvalue::CopyForDeref(src) => {
                self.copy(local, src);
            }
            Rvalue::Repeat(op, _) => {
                self.aggregate_fns(local, std::slice::from_ref(op), span);
                self.facts
                    .unsize_types
                    .insert(local, UnsizeLattice::Unknown);
            }
            Rvalue::Aggregate(kind, fields) => self.aggregate(local, kind, &fields.raw, span),
            _ => self.forget(local),
        }
        if !matches!(
            rvalue,
            Rvalue::Use(..)
                | Rvalue::CopyForDeref(_)
                | Rvalue::Ref(..)
                | Rvalue::RawPtr(..)
                | Rvalue::Cast(
                    mir::CastKind::FnPtrToPtr
                        | mir::CastKind::PtrToPtr
                        | mir::CastKind::Transmute
                        | mir::CastKind::PointerExposeProvenance,
                    ..
                )
        ) {
            StaticRefs::refer_other(&mut self.facts.static_refs, local);
        }
    }

    /// `local` may refer to the static that the constant `c` points to, or to other memory.
    fn refer_const(&mut self, local: mir::Local, c: mir::Const<'tcx>, span: Span) {
        match extract_static_def_id(self.tcx, self.caller_instance, self.typing_env, c, span) {
            Some(sdid) => StaticRefs::refer_static(&mut self.facts.static_refs, local, sdid),
            None => StaticRefs::refer_other(&mut self.facts.static_refs, local),
        }
    }

    /// `local = &src`, `&mut src` or `&raw src`. A write through a mutable borrow, or into the
    /// interior mutability of a shared one, can change the functions of `src`, unless the
    /// borrowed place holds none.
    fn borrow(&mut self, local: mir::Local, mutability: Mutability, src: &Place<'tcx>) {
        if !self.receivers.contains(&local) {
            let borrowed = self.instantiate(src.ty(self.body, self.tcx).ty);
            if (mutability.is_mut() || !borrowed.is_freeze(self.tcx, self.typing_env))
                && self.may_hold_fn_ptr(borrowed)
            {
                self.forget_fns(src.local);
            }
        }
        self.copy(local, src);
    }

    /// `local = kind { fields }`: the functions of its fields; the `dyn` types of the fields of
    /// `Option::Some(x)` and `core::fmt::Formatter`.
    fn aggregate(
        &mut self,
        local: mir::Local,
        kind: &AggregateKind<'tcx>,
        fields: &[Operand<'tcx>],
        span: Span,
    ) {
        match *kind {
            AggregateKind::Tuple => {
                self.facts.tuple_args.insert(local, fields.to_vec());
                self.facts
                    .unsize_types
                    .insert(local, UnsizeLattice::Unknown);
            }
            AggregateKind::Adt(adt_did, _, _, _, _) => self.adt_unsize(local, adt_did, fields),
            _ => {
                self.facts
                    .unsize_types
                    .insert(local, UnsizeLattice::Unknown);
            }
        }
        let holds_fields = match *kind {
            // A union reads one field as another: a function pointer from an integer.
            AggregateKind::Adt(adt_did, _, _, _, _) => !self.tcx.adt_def(adt_did).is_union(),
            AggregateKind::Tuple | AggregateKind::Array(_) | AggregateKind::Closure(..) => true,
            _ => false,
        };
        if holds_fields {
            self.aggregate_fns(local, fields, span);
        } else {
            self.forget_fns(local);
        }
    }

    /// `local` takes the functions of each of `fields` that may hold one.
    fn aggregate_fns(&mut self, local: mir::Local, fields: &[Operand<'tcx>], span: Span) {
        let max_fns = self.facts.max_fn_targets;
        let mut lattice = FnPtrLattice::Known(Vec::new());
        for field in fields {
            if !self.may_hold_fn_ptr(self.operand_ty(field)) {
                continue;
            }
            lattice.join_lattice(&self.operand_fns(field, span), max_fns);
            if matches!(lattice, FnPtrLattice::Unknown) {
                break;
            }
        }
        join_fn_lattice(&mut self.facts.fn_targets, local, &lattice, max_fns);
    }

    /// `local = op as *const _` and the other casts that keep the pointer.
    fn pointer_cast(&mut self, local: mir::Local, op: &Operand<'tcx>, span: Span) {
        match op {
            Operand::Copy(src) | Operand::Move(src) => {
                self.fns_of_local(local, src.local);
                StaticRefs::refer_local(&mut self.facts.static_refs, local, src.local);
                if is_plain_or_deref_place(src) {
                    join_map_from_key(
                        &mut self.facts.unsize_types,
                        local,
                        src.local,
                        MAX_UNSIZE_TARGETS,
                        false,
                    );
                }
            }
            Operand::Constant(c) => {
                self.refer_const(local, c.const_, span);
                self.fns_of_const(local, c.const_, span);
                self.facts
                    .unsize_types
                    .insert(local, UnsizeLattice::Unknown);
            }
            Operand::RuntimeChecks(_) => self.forget(local),
        }
    }

    /// `local = op as &dyn Trait` and the other unsizing coercions to `target_ty`.
    fn unsize_cast(
        &mut self,
        local: mir::Local,
        op: &Operand<'tcx>,
        target_ty: Ty<'tcx>,
        span: Span,
    ) {
        let src_ty = self.operand_ty(op);
        let target_ty = self.instantiate(target_ty);
        join_unsize_coercion(&mut self.facts.unsize_types, local, src_ty, target_ty);

        // Also preserve `const` fn-table provenance across `&[T; N]` -> `&[T]` unsizing!
        match op {
            Operand::Copy(src) | Operand::Move(src) => self.fns_of_local(local, src.local),
            Operand::Constant(c) => {
                self.fns_of_const(local, c.const_, span);
            }
            Operand::RuntimeChecks(_) => self.forget_fns(local),
        }
    }

    /// `local = src`, `&src` or `&raw src`: the facts of `src`, or of the closed struct field
    /// that `src` reads.
    fn copy(&mut self, local: mir::Local, src: &Place<'tcx>) {
        StaticRefs::refer_local(&mut self.facts.static_refs, local, src.local);

        let max_fns = self.facts.max_fn_targets;
        let mut resolved_fn_from_field = false;
        let mut resolved_unsize_from_field = false;
        if let Some((adt_did, fidx, fty)) = place_field_target(
            self.body,
            self.tcx,
            self.caller_instance,
            self.typing_env,
            src,
        ) {
            // The field and the local that `src` reads both hold every function that `src` may
            // hold: the smaller set is the closer one (the instances that a specialization of
            // the body passes, not the generic functions of every write of the field). The
            // field is closer than an argument placeholder, which stands for any value.
            if let Some(field_fns) = self.crate_index.get_field_fns(self.tcx, adt_did, fidx)
                && self
                    .facts
                    .fn_targets
                    .get(&src.local)
                    .and_then(FnPtrLattice::known)
                    .is_none_or(|fns| {
                        fns.len() > field_fns.len()
                            || fns
                                .iter()
                                .any(|&inst| placeholder_argument(self.tcx, inst).is_some())
                    })
            {
                join_fn_known(&mut self.facts.fn_targets, local, &field_fns, max_fns);
                resolved_fn_from_field = true;
            }
            if let Some(field_tys) = self.crate_index.get_field_unsize(self.tcx, adt_did, fidx) {
                join_unsize_known_slice(&mut self.facts.unsize_types, local, &field_tys);
                resolved_unsize_from_field = true;
            }
            // Propagate specialized `Formatter` (or wrapper struct) `unsize_types`
            // into its `&mut dyn fmt::Write` / `&dyn Trait` field!
            if !resolved_unsize_from_field
                && super::is_dyn_value_ty(self.tcx, fty)
                && join_map_from_key(
                    &mut self.facts.unsize_types,
                    local,
                    src.local,
                    MAX_UNSIZE_TARGETS,
                    false,
                )
            {
                resolved_unsize_from_field = true;
            }
        }

        if !resolved_fn_from_field {
            join_map_from_key(&mut self.facts.fn_targets, local, src.local, max_fns, false);
        }

        if !resolved_unsize_from_field {
            if is_plain_or_deref_place(src) {
                join_map_from_key(
                    &mut self.facts.unsize_types,
                    local,
                    src.local,
                    MAX_UNSIZE_TARGETS,
                    false,
                );
            } else {
                self.facts
                    .unsize_types
                    .insert(local, UnsizeLattice::Unknown);
            }
        }
    }

    /// `local = Adt { fields }`: `Option::Some(x)` and `core::fmt::Formatter` forward the known
    /// `dyn` types of their fields.
    fn adt_unsize(&mut self, local: mir::Local, adt_did: DefId, fields: &[Operand<'tcx>]) {
        let mut got_unsize = false;
        if self.tcx.is_diagnostic_item(sym::Option, adt_did) || is_formatter_adt(self.tcx, adt_did)
        {
            for field_op in fields {
                let (Operand::Copy(p) | Operand::Move(p)) = field_op else {
                    continue;
                };
                if is_plain_or_deref_place(p)
                    && join_map_from_key(
                        &mut self.facts.unsize_types,
                        local,
                        p.local,
                        MAX_UNSIZE_TARGETS,
                        true,
                    )
                {
                    got_unsize = true;
                }
            }
        }
        if !got_unsize {
            self.facts
                .unsize_types
                .insert(local, UnsizeLattice::Unknown);
        }
    }

    /// The facts of the destination of a call: `const` table fn-ptr provenances,
    /// `AtomicPtr`/`OnceLock` static loads, `Formatter::new` unsized writers, and the functions
    /// that the callee returns.
    fn call(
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
        let callee = unwrap_closure_shim(self.resolve(def_id, fn_args)?);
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
