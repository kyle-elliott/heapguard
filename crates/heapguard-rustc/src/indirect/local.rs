//! The indirect-call facts of one body: the function pointers and the concrete types behind
//! `dyn` values that each local holds.
//!
//! The functions of a local are those of every value that it holds and of the memory that
//! those values reach. They stay known while nothing else can write that memory: a mutable
//! borrow of a local, or a shared borrow of interior mutability, forgets the functions of the
//! local, and so does a cast that makes a function pointer of a value that holds none.

use super::{
    CrateIndirectIndex, FnPtrLattice, MAX_RETURN_DEPTH, ParamSpec, SpecCall, UnsizeLattice,
    build_call_spec_context, call_func_def_path, extract_const_provenance_facts,
    extract_static_def_id, instantiate_ty_local, is_const_table_forwarding_call, join_fn_known,
    join_fn_lattice, join_unsize_known, join_unsize_known_slice, join_unsize_lattice,
    operand_const_fns, operand_static_def_id, place_field_target, resolve_fn_def_instance,
};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def_id::DefId;
use rustc_middle::mir::visit::{PlaceContext, Visitor};
use rustc_middle::mir::{
    self, AggregateKind, Body, Location, Mutability, Operand, Place, Rvalue, StatementKind,
    TerminatorKind,
};
use rustc_middle::ty::{
    self, GenericArgs, Instance, InstanceKind, Ty, TyCtxt, TyKind, TypeVisitableExt, TypingEnv,
};
use rustc_span::{Span, Spanned, sym};

/// Per-body local dataflow facts for indirect `fn_ptr` resolution and `&dyn Trait` devirtualization.
#[derive(Debug)]
pub(crate) struct LocalIndirectFacts<'tcx> {
    /// The functions that each local may point to.
    pub(crate) fn_targets: FxHashMap<mir::Local, FnPtrLattice<'tcx>>,
    /// The concrete types behind the `dyn` value of each local.
    pub(crate) unsize_types: FxHashMap<mir::Local, UnsizeLattice<'tcx>>,
    /// The static that each local refers to.
    pub(crate) static_refs: FxHashMap<mir::Local, DefId>,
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
        match self.unsize_types.get(&local) {
            Some(UnsizeLattice::Known(tys)) if !tys.is_empty() => Some(tys.as_slice()),
            _ => None,
        }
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
    /// slice iterator), which moves within the memory that it reads, or a closure, whose
    /// captures only its own body writes, while no other argument holds a closure of its type
    /// to put in its place (`mem::swap`).
    fn receiver_borrows(&self) -> FxHashSet<mir::Local> {
        let mut uses = UseCounts(vec![0; self.body.local_decls.len()]);
        uses.visit_body(self.body);
        let mut receivers = FxHashSet::default();
        for bb_data in self.body.basic_blocks.iter() {
            let TerminatorKind::Call { func, args, .. } = &bb_data.terminator.kind else {
                continue;
            };
            for (index, arg) in args.iter().enumerate() {
                let (Operand::Copy(borrow) | Operand::Move(borrow)) = &arg.node else {
                    continue;
                };
                // Its one assignment and this use.
                if borrow.projection.is_empty()
                    && uses.0[borrow.local.as_usize()] == 2
                    && self.keeps_argument_fns(func, args, index)
                {
                    receivers.insert(borrow.local);
                }
            }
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
        let borrowed = self.operand_ty(&args[index].node).peel_refs();
        if matches!(borrowed.kind(), TyKind::Closure(..)) {
            return args.iter().enumerate().all(|(other, arg)| {
                other == index
                    || !self
                        .operand_ty(&arg.node)
                        .walk()
                        .any(|t| t == borrowed.into())
            });
        }
        if index > 0 {
            return false;
        }
        let Some((def_id, fn_args)) = self.fn_def(func) else {
            return false;
        };
        let Some(callee) = self.resolve(def_id, fn_args) else {
            return false;
        };
        let callee_def = callee.def_id();
        matches!(
            tcx.crate_name(callee_def.krate).as_str(),
            "core" | "alloc" | "std"
        ) && is_const_table_forwarding_call(&tcx.def_path_str(callee_def))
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
        let env = if args.has_param() {
            self.typing_env
        } else {
            TypingEnv::fully_monomorphized()
        };
        Instance::try_resolve(self.tcx, env, def_id, args)
            .ok()
            .flatten()
    }

    /// `ty`, instantiated for the caller.
    fn instantiate(&self, ty: Ty<'tcx>) -> Ty<'tcx> {
        instantiate_ty_local(self.tcx, self.caller_instance, self.typing_env, ty).unwrap_or(ty)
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
        if let Some(src_lat) = self.facts.fn_targets.get(&src).cloned() {
            join_fn_lattice(
                &mut self.facts.fn_targets,
                local,
                &src_lat,
                self.facts.max_fn_targets,
            );
        } else {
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
                if let Some(inst) = resolve_fn_def_instance(self.tcx, self.typing_env, inst_ty) {
                    join_fn_known(
                        &mut self.facts.fn_targets,
                        local,
                        &[inst],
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
                } else {
                    self.pointer_cast(local, op, span);
                }
            }
            Rvalue::Cast(
                mir::CastKind::PointerCoercion(ty::adjustment::PointerCoercion::Unsize, _),
                op,
                _,
            ) => self.unsize_cast(local, op, span),
            Rvalue::Use(Operand::Constant(c), _) => {
                if let Some(sdid) = extract_static_def_id(
                    self.tcx,
                    self.caller_instance,
                    self.typing_env,
                    c.const_,
                    span,
                ) {
                    self.facts.static_refs.insert(local, sdid);
                }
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
                if let Some(&sdid) = self.facts.static_refs.get(&src.local) {
                    self.facts.static_refs.insert(local, sdid);
                }
                if let Some(src_unsize) = self.facts.unsize_types.get(&src.local).cloned() {
                    join_unsize_lattice(&mut self.facts.unsize_types, local, &src_unsize);
                }
            }
            Operand::Constant(c) => {
                self.fns_of_const(local, c.const_, span);
                self.facts
                    .unsize_types
                    .insert(local, UnsizeLattice::Unknown);
            }
            Operand::RuntimeChecks(_) => self.forget(local),
        }
    }

    /// `local = op as &dyn Trait` and the other unsizing coercions.
    fn unsize_cast(&mut self, local: mir::Local, op: &Operand<'tcx>, span: Span) {
        let src_ty = self.operand_ty(op);
        if matches!(src_ty.peel_refs().kind(), TyKind::Dynamic(..)) {
            self.facts
                .unsize_types
                .insert(local, UnsizeLattice::Unknown);
        } else {
            join_unsize_known(&mut self.facts.unsize_types, local, src_ty);
        }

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
        if let Some(&sdid) = self.facts.static_refs.get(&src.local) {
            self.facts.static_refs.insert(local, sdid);
        }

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
            if let Some(field_fns) = self.crate_index.get_field_fns(adt_did, fidx) {
                join_fn_known(&mut self.facts.fn_targets, local, field_fns, max_fns);
                resolved_fn_from_field = true;
            }
            if let Some(field_tys) = self.crate_index.get_field_unsize(adt_did, fidx) {
                join_unsize_known_slice(&mut self.facts.unsize_types, local, field_tys);
                resolved_unsize_from_field = true;
            }
            // Propagate specialized `Formatter` (or wrapper struct) `unsize_types`
            // into its `&mut dyn fmt::Write` / `&dyn Trait` field!
            if !resolved_unsize_from_field
                && super::is_dyn_value_ty(self.tcx, fty)
                && let Some(src_unsize) = self.facts.unsize_types.get(&src.local).cloned()
            {
                join_unsize_lattice(&mut self.facts.unsize_types, local, &src_unsize);
                resolved_unsize_from_field = true;
            }
        }

        if !resolved_fn_from_field
            && let Some(src_lat) = self.facts.fn_targets.get(&src.local).cloned()
        {
            join_fn_lattice(&mut self.facts.fn_targets, local, &src_lat, max_fns);
        }

        if !resolved_unsize_from_field {
            let simple_proj = src.projection.is_empty()
                || matches!(src.projection.as_slice(), [mir::ProjectionElem::Deref]);
            if !simple_proj {
                self.facts
                    .unsize_types
                    .insert(local, UnsizeLattice::Unknown);
            } else if let Some(src_unsize) = self.facts.unsize_types.get(&src.local).cloned() {
                join_unsize_lattice(&mut self.facts.unsize_types, local, &src_unsize);
            }
        }
    }

    /// `local = Adt { fields }`: `Option::Some(x)` and `core::fmt::Formatter` forward the known
    /// `dyn` types of their fields.
    fn adt_unsize(&mut self, local: mir::Local, adt_did: DefId, fields: &[Operand<'tcx>]) {
        let mut got_unsize = false;
        if self.tcx.is_diagnostic_item(sym::Option, adt_did)
            || self
                .tcx
                .opt_item_name(adt_did)
                .is_some_and(|n| n.as_str() == "Formatter")
        {
            for field_op in fields {
                let (Operand::Copy(p) | Operand::Move(p)) = field_op else {
                    continue;
                };
                if let Some(u) = self.facts.unsize_types.get(&p.local).cloned()
                    && matches!(u, UnsizeLattice::Known(_))
                {
                    join_unsize_lattice(&mut self.facts.unsize_types, local, &u);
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
        let (propagated_fn, propagated_unsize) = if self.is_potential_forwarding_call(func)
            && let Some(callee_path) = call_func_def_path(self.tcx, func)
        {
            self.forward_call(&callee_path, args, dest, call_span)
        } else {
            (false, false)
        };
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
        let callee = self.resolve(def_id, fn_args)?;
        let InstanceKind::Item(callee_def) = callee.def else {
            return None;
        };
        if !tcx.is_mir_available(callee_def) || tcx.is_foreign_item(callee_def) {
            return None;
        }
        let callee_env = if callee.args.has_param() {
            self.typing_env
        } else {
            TypingEnv::fully_monomorphized()
        };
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

    /// Cheap pre-filter by interned item name so `forward_call` avoids formatting `def_path_str`
    /// on calls that cannot match any forwarding rule.
    fn is_potential_forwarding_call(&self, func: &Operand<'tcx>) -> bool {
        let Operand::Constant(c) = func else {
            return false;
        };
        let TyKind::FnDef(def_id, _) = c.const_.ty().kind() else {
            return false;
        };
        self.tcx.opt_item_name(*def_id).is_some_and(|name| {
            matches!(
                name.as_str(),
                "load"
                    | "swap"
                    | "get"
                    | "get_or_init"
                    | "get_or_try_init"
                    | "force"
                    | "new"
                    | "new_v1"
                    | "into_iter"
                    | "iter"
                    | "next"
                    | "first"
                    | "last"
                    | "index"
                    | "as_slice"
                    | "deref"
                    | "deref_mut"
                    | "copied"
                    | "cloned"
                    | "clone"
                    | "as_ref"
                    | "as_mut"
                    | "as_deref"
                    | "as_deref_mut"
                    | "unwrap"
                    | "unwrap_unchecked"
                    | "expect"
                    | "transmute"
            )
        })
    }

    /// Forwards the facts of the first argument of `callee_path` to `dest`; whether the call
    /// forwarded function pointers and `dyn` types.
    fn forward_call(
        &mut self,
        callee_path: &str,
        args: &[Spanned<Operand<'tcx>>],
        dest: mir::Local,
        call_span: Span,
    ) -> (bool, bool) {
        let Some(receiver) = args.first().map(|arg| &arg.node) else {
            return (false, false);
        };
        let max_fns = self.facts.max_fn_targets;
        let mut propagated_fn = false;
        let mut propagated_unsize = false;
        let arg0_local = match receiver {
            Operand::Copy(p) | Operand::Move(p) => Some(p.local),
            _ => None,
        };

        // 1. `AtomicPtr::load/swap`, `OnceLock::get/get_or_init/get_or_try_init`, `OnceCell::get`,
        //    `LazyLock::force/deref`, `LazyCell::force/deref`
        let is_atomic_ptr =
            callee_path.contains("AtomicPtr") || callee_path.contains("atomic::Atomic");
        let is_once_cell = callee_path.contains("OnceLock") || callee_path.contains("OnceCell");
        let is_lazy_deref = (callee_path.ends_with("::deref") || callee_path.ends_with("::force"))
            && matches!(
                self.operand_ty(receiver).peel_refs().kind(),
                TyKind::Adt(adt, _)
                    if matches!(self.tcx.crate_name(adt.did().krate).as_str(), "core" | "std")
                        && self
                            .tcx
                            .opt_item_name(adt.did())
                            .is_some_and(|n| matches!(n.as_str(), "LazyLock" | "LazyCell"))
            );
        if ((is_atomic_ptr && (callee_path.ends_with("::load") || callee_path.ends_with("::swap")))
            || (is_once_cell
                && (callee_path.ends_with("::get")
                    || callee_path.ends_with("::get_or_init")
                    || callee_path.ends_with("::get_or_try_init")))
            || is_lazy_deref)
            && let Some(sdid) = operand_static_def_id(
                self.tcx,
                self.caller_instance,
                self.typing_env,
                receiver,
                &self.facts.static_refs,
                call_span,
            )
            && let Some(sfns) = self.crate_index.get_static_fns(sdid)
        {
            join_fn_known(&mut self.facts.fn_targets, dest, sfns, max_fns);
            propagated_fn = true;
        }
        // 2. `core::fmt::Formatter::new` (forwards concrete `&mut dyn fmt::Write`)
        if (callee_path.ends_with("::Formatter::new")
            || callee_path.ends_with("::Formatter::new_v1"))
            && let Some(src_local) = arg0_local
            && let Some(u) = self
                .facts
                .unsize_types
                .get(&src_local)
                .filter(|u| matches!(u, UnsizeLattice::Known(_)))
                .cloned()
        {
            join_unsize_lattice(&mut self.facts.unsize_types, dest, &u);
            propagated_unsize = true;
        }
        // 3. Slice/array/Option iterators, accessors & `transmute`
        if !propagated_fn
            && (is_const_table_forwarding_call(callee_path) || callee_path.ends_with("::transmute"))
            && let Some(fns) = operand_const_fns(
                self.tcx,
                self.caller_instance,
                self.typing_env,
                receiver,
                &self.facts,
                call_span,
            )
        {
            join_fn_known(&mut self.facts.fn_targets, dest, &fns, max_fns);
            propagated_fn = true;
        }
        // 4. `Option::unwrap` / `expect` / `as_ref` / `as_deref` / `deref` / `Arc::clone` / `Rc::clone`
        //    forwarding unsize
        if !propagated_unsize && let Some(src_local) = arg0_local {
            let is_smart_ptr_clone = callee_path.ends_with("::clone")
                && matches!(
                    self.operand_ty(receiver).peel_refs().kind(),
                    TyKind::Adt(adt, _) if super::is_smart_ptr_adt(self.tcx, *adt)
                );
            if ([
                "::deref",
                "::deref_mut",
                "::as_ref",
                "::as_mut",
                "::as_deref",
                "::as_deref_mut",
                "::unwrap",
                "::unwrap_unchecked",
                "::expect",
            ]
            .iter()
            .any(|suffix| callee_path.ends_with(suffix))
                || is_smart_ptr_clone)
                && let Some(u) = self
                    .facts
                    .unsize_types
                    .get(&src_local)
                    .filter(|u| matches!(u, UnsizeLattice::Known(_)))
                    .cloned()
            {
                join_unsize_lattice(&mut self.facts.unsize_types, dest, &u);
                propagated_unsize = true;
            }
        }
        (propagated_fn, propagated_unsize)
    }
}
