//! The crate-wide index of the function pointers and `dyn` values that closed statics and
//! struct fields hold, and the memos of the walk: the functions that calls return and the
//! types that may hold a function pointer.

use super::{
    ConstProvenanceFacts, FnPtrLattice, LocalIndirectFacts, ParamSpec, SpecContext, UnsizeLattice,
    call_func_def_path, extract_const_provenance_facts, instantiate_ty_local, is_direct_fn_ptr_ty,
    is_dyn_value_ty, is_null_or_none_constant, join_fn_known, join_unsize_known,
    join_unsize_known_slice, operand_const_fns, operand_static_def_id, place_field_target,
    resolve_fn_def_instance, spec, walk_allocs,
};
use rustc_hash::FxHashMap;
use rustc_hir::def::DefKind;
use rustc_hir::def_id::DefId;
use rustc_middle::middle::privacy::EffectiveVisibilities;
use rustc_middle::mir::{
    self, AggregateKind, BasicBlockData, Body, Operand, Place, Rvalue, StatementKind,
    TerminatorKind,
};
use rustc_middle::ty::{
    self, GenericArgs, Instance, Ty, TyCtxt, TyKind, TypeVisitableExt, TypingEnv,
};
use rustc_span::Span;
use std::cell::RefCell;

/// Whole-crate sound flow index for:
/// 1. Crate-local non-exported `static AtomicPtr` / `OnceLock` / `OnceCell` storing `fn(...)`
///    (e.g., runtime SIMD dispatch tables like `memchr` / crypto dispatch).
/// 2. Crate-local non-exported struct fields storing `fn(...)` / `Option<fn(...)>` (hand-rolled vtables).
/// 3. Crate-local non-exported struct fields storing `&dyn Trait` / `Box<dyn Trait>`.
///
/// Any unknown write or publicly writable field poisons the entry so resolution stays sound.
#[derive(Debug)]
pub(crate) struct CrateIndirectIndex<'tcx> {
    static_fns: FxHashMap<DefId, FnPtrLattice<'tcx>>,
    field_fns: FxHashMap<(DefId, usize), FnPtrLattice<'tcx>>,
    field_unsize: FxHashMap<(DefId, usize), UnsizeLattice<'tcx>>,
    /// The number of functions that one value may point to.
    max_fn_targets: usize,
    /// The functions that each instance returns under each specialization of its parameters.
    returns: RefCell<FxHashMap<(Instance<'tcx>, SpecContext<'tcx>), FnPtrLattice<'tcx>>>,
    /// Whether a value of each type may hold a function pointer.
    fn_holding: RefCell<FxHashMap<(TypingEnv<'tcx>, Ty<'tcx>), bool>>,
}

/// The state of [`CrateIndirectIndex::build`].
struct IndexBuilder<'a, 'tcx> {
    tcx: TyCtxt<'tcx>,
    /// The crate is a binary, so none of its items is exported.
    is_bin: bool,
    vis: &'a EffectiveVisibilities,
    /// The index without facts, for the bodies that the scan reads on its own.
    empty: CrateIndirectIndex<'tcx>,
    index: CrateIndirectIndex<'tcx>,
}

/// One body that the scan reads.
struct ScannedBody<'a, 'tcx> {
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &'a Body<'tcx>,
    facts: LocalIndirectFacts<'tcx>,
}

impl<'tcx> CrateIndirectIndex<'tcx> {
    /// The index without facts, where one value may point to `max_fn_targets` functions.
    fn new(max_fn_targets: usize) -> Self {
        Self {
            static_fns: FxHashMap::default(),
            field_fns: FxHashMap::default(),
            field_unsize: FxHashMap::default(),
            max_fn_targets,
            returns: RefCell::default(),
            fn_holding: RefCell::default(),
        }
    }

    /// Scan all local statics and MIR bodies once per crate to build sound closed sets, where
    /// one value may point to `max_fn_targets` functions.
    pub(crate) fn build(tcx: TyCtxt<'tcx>, max_fn_targets: usize) -> Self {
        let mut builder = IndexBuilder {
            tcx,
            is_bin: tcx.entry_fn(()).is_some(),
            vis: tcx.effective_visibilities(()),
            empty: Self::new(max_fn_targets),
            index: Self::new(max_fn_targets),
        };
        builder.seed_statics();
        for local_def_id in tcx.hir_body_owners() {
            builder.scan_body(local_def_id.to_def_id());
        }
        builder.index
    }

    /// The number of functions that one value may point to.
    pub(crate) fn max_fn_targets(&self) -> usize {
        self.max_fn_targets
    }

    /// Whether a value of `ty` may hold a function pointer.
    pub(crate) fn may_hold_fn_ptr(
        &self,
        tcx: TyCtxt<'tcx>,
        typing_env: TypingEnv<'tcx>,
        ty: Ty<'tcx>,
    ) -> bool {
        if let Some(&holds) = self.fn_holding.borrow().get(&(typing_env, ty)) {
            return holds;
        }
        let holds = spec::may_hold_fn_ptr(tcx, typing_env, ty);
        self.fn_holding.borrow_mut().insert((typing_env, ty), holds);
        holds
    }

    /// The functions that `callee` returns under `spec`, which `compute` finds the first time.
    pub(super) fn returned_fns(
        &self,
        callee: Instance<'tcx>,
        spec: SpecContext<'tcx>,
        compute: impl FnOnce(&[(usize, ParamSpec<'tcx>)]) -> FnPtrLattice<'tcx>,
    ) -> FnPtrLattice<'tcx> {
        let key = (callee, spec);
        if let Some(returned) = self.returns.borrow().get(&key) {
            return returned.clone();
        }
        // A recursive call computes its own entry: the borrow ends before `compute` runs.
        let returned = compute(&key.1);
        self.returns.borrow_mut().insert(key, returned.clone());
        returned
    }

    /// The functions that a closed static holds.
    pub(crate) fn get_static_fns(&self, static_did: DefId) -> Option<&[Instance<'tcx>]> {
        self.static_fns
            .get(&static_did)
            .and_then(FnPtrLattice::known)
    }

    /// The functions that a closed struct field holds.
    pub(crate) fn get_field_fns(
        &self,
        adt_did: DefId,
        field_idx: usize,
    ) -> Option<&[Instance<'tcx>]> {
        self.field_fns
            .get(&(adt_did, field_idx))
            .and_then(FnPtrLattice::known)
    }

    /// The concrete types behind the `dyn` value of a closed struct field.
    pub(crate) fn get_field_unsize(&self, adt_did: DefId, field_idx: usize) -> Option<&[Ty<'tcx>]> {
        match self.field_unsize.get(&(adt_did, field_idx)) {
            Some(UnsizeLattice::Known(tys)) if !tys.is_empty() => Some(tys.as_slice()),
            _ => None,
        }
    }
}

impl<'tcx> IndexBuilder<'_, 'tcx> {
    /// No other crate can write the static.
    fn is_closed_static(&self, def_id: DefId) -> bool {
        def_id
            .as_local()
            .is_some_and(|local_id| self.is_bin || !self.vis.is_exported(local_id))
    }

    /// No other crate can write the field.
    fn is_closed_adt_field(&self, adt_did: DefId, field_idx: usize) -> bool {
        let Some(local_adt) = adt_did.as_local() else {
            return false;
        };
        if self.is_bin || !self.vis.is_exported(local_adt) {
            return true;
        }
        let adt_def = self.tcx.adt_def(adt_did);
        adt_def.is_struct()
            && adt_def
                .non_enum_variant()
                .fields
                .iter()
                .nth(field_idx)
                .and_then(|f| f.did.as_local())
                .is_some_and(|f_local| !self.vis.is_exported(f_local))
    }

    /// Seeds the closed statics from their initializers (e.g.,
    /// `static FN: AtomicPtr<()> = AtomicPtr::new(detect as *mut ());`).
    fn seed_statics(&mut self) {
        let tcx = self.tcx;
        for local_def_id in tcx.hir_body_owners() {
            let def_id = local_def_id.to_def_id();
            if !matches!(tcx.def_kind(def_id), DefKind::Static { .. })
                || !self.is_closed_static(def_id)
            {
                continue;
            }
            let Ok(alloc) = tcx.eval_static_initializer(def_id) else {
                continue;
            };
            let static_ty = tcx
                .type_of(def_id)
                .instantiate_identity()
                .skip_normalization();
            if let Some(lazy_init) = self.lazy_lock_init_fns(def_id, static_ty, alloc) {
                match lazy_init {
                    FnPtrLattice::Known(fns) if !fns.is_empty() => join_fn_known(
                        &mut self.index.static_fns,
                        def_id,
                        &fns,
                        self.index.max_fn_targets,
                    ),
                    FnPtrLattice::Unknown => {
                        self.index.static_fns.insert(def_id, FnPtrLattice::Unknown);
                    }
                    FnPtrLattice::Known(_) => {}
                }
                continue;
            }
            let mut facts = ConstProvenanceFacts::new();
            let provenances = alloc.inner().provenance().ptrs().iter();
            walk_allocs(
                tcx,
                provenances.map(|(_, prov)| prov.alloc_id()).collect(),
                self.index.max_fn_targets,
                &mut facts,
            );
            match facts.known_fns() {
                Some(fns) => join_fn_known(
                    &mut self.index.static_fns,
                    def_id,
                    fns,
                    self.index.max_fn_targets,
                ),
                None if !facts.complete => {
                    self.index.static_fns.insert(def_id, FnPtrLattice::Unknown);
                }
                None => {}
            }
        }
    }

    /// For a closed `static LazyLock<T, F>` / `LazyCell<T, F>`, resolves the function pointers
    /// returned by its initializer `F` (rather than `F` itself).
    fn lazy_lock_init_fns(
        &self,
        def_id: DefId,
        static_ty: Ty<'tcx>,
        alloc: rustc_middle::mir::interpret::ConstAllocation<'tcx>,
    ) -> Option<FnPtrLattice<'tcx>> {
        let tcx = self.tcx;
        let TyKind::Adt(adt, args) = static_ty.kind() else {
            return None;
        };
        if !matches!(tcx.crate_name(adt.did().krate).as_str(), "core" | "std")
            || !tcx
                .opt_item_name(adt.did())
                .is_some_and(|n| matches!(n.as_str(), "LazyLock" | "LazyCell"))
        {
            return None;
        }
        let val_ty = args.types().next()?;
        let init_ty = args.types().nth(1)?;
        let env = TypingEnv::non_body_analysis(tcx, def_id);
        if !self.index.may_hold_fn_ptr(tcx, env, val_ty) {
            return Some(FnPtrLattice::Known(Vec::new()));
        }

        // Case 1: `LazyLock<T, ClosureOrFnDef>` where `F` is a concrete closure / fn item.
        if let Some(init_inst) = resolve_fn_def_instance(tcx, env, init_ty) {
            return Some(match self.return_fn_targets(init_inst) {
                Some(fns) => FnPtrLattice::Known(fns),
                None => FnPtrLattice::Unknown,
            });
        }

        // Case 2: default `LazyLock<T, fn() -> T>` where the initializer fn ptr lives in memory.
        let mut facts = ConstProvenanceFacts::new();
        let provenances = alloc.inner().provenance().ptrs().iter();
        walk_allocs(
            tcx,
            provenances.map(|(_, prov)| prov.alloc_id()).collect(),
            self.index.max_fn_targets,
            &mut facts,
        );
        let Some(init_fns) = facts.known_fns() else {
            return Some(FnPtrLattice::Unknown);
        };
        let mut combined = FnPtrLattice::Known(Vec::new());
        for &init_inst in init_fns {
            match self.return_fn_targets(init_inst) {
                Some(ret_fns) => combined.join_known(&ret_fns, self.index.max_fn_targets),
                None => return Some(FnPtrLattice::Unknown),
            }
        }
        Some(combined)
    }

    /// Records the writes of one function or closure into closed statics and fields.
    fn scan_body(&mut self, def_id: DefId) {
        let tcx = self.tcx;
        if !tcx.is_mir_available(def_id)
            || !matches!(
                tcx.def_kind(def_id),
                DefKind::Fn | DefKind::AssocFn | DefKind::Closure | DefKind::SyntheticCoroutineBody
            )
        {
            return;
        }
        // `#[derive(Clone)]` only copies existing fields from `&self` into a new `Self`
        // without introducing any new `fn_ptr` or `dyn` concrete types; scanning it with
        // an empty index would spuriously self-poison `#[derive(Clone)]` structs!
        if crate::span::is_from_derive_macro(tcx.def_span(def_id))
            && tcx.def_path_str(def_id).ends_with("::clone")
        {
            return;
        }
        let instance = Instance::new_raw(def_id, GenericArgs::identity_for_item(tcx, def_id));
        let typing_env = TypingEnv::non_body_analysis(tcx, def_id);
        let body = tcx.optimized_mir(def_id);
        let scanned = ScannedBody {
            instance,
            typing_env,
            body,
            facts: LocalIndirectFacts::compute(body, tcx, instance, typing_env, &[], &self.empty),
        };

        for (_, bb_data) in mir::traversal::reverse_postorder(body) {
            if bb_data.is_cleanup {
                continue;
            }
            for stmt in &bb_data.statements {
                if let StatementKind::Assign(assign) = &stmt.kind {
                    let (place, rvalue) = &**assign;
                    self.scan_assign(&scanned, place, rvalue, stmt.source_info.span);
                }
            }
            self.scan_static_write(&scanned, bb_data);
        }
    }

    /// The writes of `place = rvalue` into closed fields.
    fn scan_assign(
        &mut self,
        scanned: &ScannedBody<'_, 'tcx>,
        place: &Place<'tcx>,
        rvalue: &Rvalue<'tcx>,
        span: Span,
    ) {
        let tcx = self.tcx;
        // Aggregate construction: `MyStruct { cb: my_fn, handler: Box::new(x) }`
        if let Rvalue::Aggregate(kind, fields) = rvalue
            && let AggregateKind::Adt(adt_did, _vidx, _, _, _) = **kind
            && tcx.adt_def(adt_did).is_struct()
        {
            for (fidx, field_op) in fields.iter().enumerate() {
                if !self.is_closed_adt_field(adt_did, fidx) {
                    continue;
                }
                let fty = field_op.ty(scanned.body, tcx);
                let fty = instantiate_ty_local(tcx, scanned.instance, scanned.typing_env, fty)
                    .unwrap_or(fty);
                self.record_field_write(scanned, (adt_did, fidx), fty, field_op, span);
            }
        }

        // Direct field assignment: `self.cb = new_fn` / `self.handler = Box::new(x)`
        let Some((adt_did, fidx, fty)) = place_field_target(
            scanned.body,
            tcx,
            scanned.instance,
            scanned.typing_env,
            place,
        ) else {
            return;
        };
        if !self.is_closed_adt_field(adt_did, fidx) {
            return;
        }
        let field = (adt_did, fidx);
        let source_ty = |op: &Operand<'tcx>| {
            let raw_ty = op.ty(scanned.body, tcx);
            instantiate_ty_local(tcx, scanned.instance, scanned.typing_env, raw_ty)
                .unwrap_or(raw_ty)
        };
        match rvalue {
            Rvalue::Use(op, _) => self.record_field_write(scanned, field, fty, op, span),
            Rvalue::Cast(
                mir::CastKind::PointerCoercion(
                    ty::adjustment::PointerCoercion::ReifyFnPointer(_)
                    | ty::adjustment::PointerCoercion::ClosureFnPointer(_),
                    _,
                ),
                op,
                _,
            ) => {
                if let Some(inst) = resolve_fn_def_instance(tcx, scanned.typing_env, source_ty(op))
                {
                    join_fn_known(
                        &mut self.index.field_fns,
                        field,
                        &[inst],
                        self.index.max_fn_targets,
                    );
                } else {
                    self.index.field_fns.insert(field, FnPtrLattice::Unknown);
                }
            }
            Rvalue::Cast(
                mir::CastKind::PointerCoercion(ty::adjustment::PointerCoercion::Unsize, _),
                op,
                _,
            ) => {
                let src_ty = source_ty(op);
                if matches!(src_ty.peel_refs().kind(), TyKind::Dynamic(..)) {
                    self.index
                        .field_unsize
                        .insert(field, UnsizeLattice::Unknown);
                } else {
                    join_unsize_known(&mut self.index.field_unsize, field, src_ty);
                }
            }
            _ => {
                if is_direct_fn_ptr_ty(tcx, fty) {
                    self.index.field_fns.insert(field, FnPtrLattice::Unknown);
                }
                if is_dyn_value_ty(tcx, fty) {
                    self.index
                        .field_unsize
                        .insert(field, UnsizeLattice::Unknown);
                }
            }
        }
    }

    /// The write of `op` into the closed field `field` of type `fty`.
    fn record_field_write(
        &mut self,
        scanned: &ScannedBody<'_, 'tcx>,
        field: (DefId, usize),
        fty: Ty<'tcx>,
        op: &Operand<'tcx>,
        span: Span,
    ) {
        let tcx = self.tcx;
        if is_direct_fn_ptr_ty(tcx, fty) {
            if let Some(fns) = operand_const_fns(
                tcx,
                scanned.instance,
                scanned.typing_env,
                op,
                &scanned.facts,
                span,
            ) {
                join_fn_known(
                    &mut self.index.field_fns,
                    field,
                    &fns,
                    self.index.max_fn_targets,
                );
            } else if !is_null_or_none_constant(op) {
                self.index.field_fns.insert(field, FnPtrLattice::Unknown);
            }
        }
        if is_dyn_value_ty(tcx, fty) {
            let mut resolved = false;
            match op {
                Operand::Copy(p) | Operand::Move(p) => {
                    if let Some(tys) = scanned.facts.get_unsize_set(p.local) {
                        join_unsize_known_slice(&mut self.index.field_unsize, field, tys);
                        resolved = true;
                    }
                }
                Operand::Constant(c) => {
                    let f = extract_const_provenance_facts(
                        tcx,
                        scanned.instance,
                        scanned.typing_env,
                        c.const_,
                        span,
                        self.index.max_fn_targets,
                    );
                    if f.complete && !f.vtable_tys.is_empty() {
                        join_unsize_known_slice(&mut self.index.field_unsize, field, &f.vtable_tys);
                        resolved = true;
                    }
                }
                Operand::RuntimeChecks(_) => {}
            }
            if !resolved && !is_null_or_none_constant(op) {
                self.index
                    .field_unsize
                    .insert(field, UnsizeLattice::Unknown);
            }
        }
    }

    /// The writes of a call into a closed `static AtomicPtr` / `OnceLock` / `OnceCell`.
    fn scan_static_write(
        &mut self,
        scanned: &ScannedBody<'_, 'tcx>,
        bb_data: &BasicBlockData<'tcx>,
    ) {
        let tcx = self.tcx;
        let TerminatorKind::Call { func, args, .. } = &bb_data.terminator.kind else {
            return;
        };
        let Some(callee_path) = call_func_def_path(tcx, func) else {
            return;
        };
        let span = bb_data.terminator.source_info.span;
        let is_atomic_ptr =
            callee_path.contains("AtomicPtr") || callee_path.contains("atomic::Atomic");
        let is_once_cell = callee_path.contains("OnceLock") || callee_path.contains("OnceCell");
        let store_arg_idx = if (is_atomic_ptr
            && (callee_path.ends_with("::store") || callee_path.ends_with("::swap")))
            || (is_once_cell && callee_path.ends_with("::set"))
        {
            Some(1usize)
        } else if is_atomic_ptr
            && (callee_path.ends_with("::compare_exchange")
                || callee_path.ends_with("::compare_exchange_weak"))
        {
            Some(2usize)
        } else {
            None
        };
        let closed_static = |builder: &Self, op: &Operand<'tcx>| {
            operand_static_def_id(
                tcx,
                scanned.instance,
                scanned.typing_env,
                op,
                &scanned.facts.static_refs,
                span,
            )
            .filter(|&static_did| builder.is_closed_static(static_did))
        };

        if let Some(val_idx) = store_arg_idx {
            if let (Some(target_arg), Some(val_arg)) = (args.first(), args.get(val_idx))
                && let Some(static_did) = closed_static(self, &target_arg.node)
            {
                if let Some(fns) = operand_const_fns(
                    tcx,
                    scanned.instance,
                    scanned.typing_env,
                    &val_arg.node,
                    &scanned.facts,
                    span,
                ) {
                    join_fn_known(
                        &mut self.index.static_fns,
                        static_did,
                        &fns,
                        self.index.max_fn_targets,
                    );
                } else if !is_null_or_none_constant(&val_arg.node) {
                    self.index
                        .static_fns
                        .insert(static_did, FnPtrLattice::Unknown);
                }
            }
        } else if is_once_cell
            && (callee_path.ends_with("::get_or_init")
                || callee_path.ends_with("::get_or_try_init"))
            && let (Some(target_arg), Some(init_arg)) = (args.first(), args.get(1))
            && let Some(static_did) = closed_static(self, &target_arg.node)
        {
            let init_ty = init_arg.node.ty(scanned.body, tcx);
            let init_ty = instantiate_ty_local(tcx, scanned.instance, scanned.typing_env, init_ty)
                .unwrap_or(init_ty);
            let ret_fns = resolve_fn_def_instance(tcx, scanned.typing_env, init_ty)
                .and_then(|init_inst| self.return_fn_targets(init_inst));
            if let Some(ret_fns) = ret_fns {
                join_fn_known(
                    &mut self.index.static_fns,
                    static_did,
                    &ret_fns,
                    self.index.max_fn_targets,
                );
            } else {
                self.index
                    .static_fns
                    .insert(static_did, FnPtrLattice::Unknown);
            }
        }
    }

    /// The functions that `inst` returns, when they are known.
    fn return_fn_targets(&self, inst: Instance<'tcx>) -> Option<Vec<Instance<'tcx>>> {
        let tcx = self.tcx;
        // A non-capturing closure coerced to `fn() -> T` (e.g. `LazyLock::new(|| my_fn)`)
        // is stored as a `ClosureOnceShim` whose `def_id()` is `FnOnce::call_once` (no MIR);
        // unwrap to the underlying closure body.
        let resolved_inst = if matches!(inst.def, ty::InstanceKind::Shim(..))
            && let Some(first_ty) = inst.args.types().next()
            && let TyKind::Closure(closure_did, closure_args) = first_ty.kind()
        {
            Instance::new_raw(*closure_did, *closure_args)
        } else {
            inst
        };
        let def_id = resolved_inst.def_id();
        if !tcx.is_mir_available(def_id) {
            return None;
        }
        let body = tcx.optimized_mir(def_id);
        let env = if resolved_inst.args.has_param() {
            TypingEnv::non_body_analysis(tcx, def_id)
        } else {
            TypingEnv::fully_monomorphized()
        };
        let facts = LocalIndirectFacts::compute(body, tcx, resolved_inst, env, &[], &self.empty);
        facts
            .fn_targets
            .get(&mir::RETURN_PLACE)
            .and_then(FnPtrLattice::known)
            .map(<[_]>::to_vec)
    }
}
