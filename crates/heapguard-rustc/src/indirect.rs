//! Sound static resolution of indirect function pointers (`const`/`static` tables,
//! `std::thread::LocalKey`, `ReifyFnPointer`) and 1-CFA call-site argument specialization
//! for `&dyn Trait` / `&mut dyn FnMut` / `fn(...)` parameters.

use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::interpret::{AllocId, GlobalAlloc, Scalar};
use rustc_middle::mir::{
    self, AggregateKind, Body, ConstValue, Operand, Place, ProjectionElem, Rvalue, StatementKind,
    TerminatorKind,
};
use rustc_middle::ty::{
    self, EarlyBinder, GenericArgs, Instance, PolyFnSig, Ty, TyCtxt, TyKind, TypeVisitableExt,
    TypingEnv,
};
use rustc_span::{Span, Spanned};

/// Maximum number of concrete function targets extracted from a single `const`/`static` allocation.
const MAX_CONST_FN_TARGETS: usize = 64;
/// Maximum number of concrete unsized types tracked for a single private struct field or local.
const MAX_UNSIZE_TARGETS: usize = 16;
/// Maximum pointer-chasing depth when walking `GlobalAlloc::Memory` / `Static` provenances.
const MAX_ALLOC_WALK_DEPTH: usize = 4;
/// Maximum 1-CFA specialization nesting depth.
pub const MAX_SPEC_DEPTH: usize = 4;
/// Maximum number of specialized variants per base call-graph node key.
pub const MAX_SPECS_PER_NODE: usize = 32;

/// Parameter specialization passed from a callsite into a callee (1-CFA).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ParamSpec<'tcx> {
    /// Parameter carries a known concrete type unsized to a `dyn Trait` reference/pointer/Box.
    UnsizeConcrete(Ty<'tcx>),
    /// Parameter carries a closed set of concrete callable instances (e.g., `ReifyFnPointer`
    /// argument or `&'static LocalKey<T>` / `&'static ConstTable` constant provenance).
    ConstFns(Vec<Instance<'tcx>>),
}

/// Ordered list of `(1-based MIR param local index, ParamSpec)`.
pub type SpecContext<'tcx> = Vec<(usize, ParamSpec<'tcx>)>;

/// Lattice value for known concrete function targets stored in a MIR local.
#[derive(Debug, Clone)]
pub enum FnPtrLattice<'tcx> {
    Known(Vec<Instance<'tcx>>),
    Unknown,
}

impl<'tcx> FnPtrLattice<'tcx> {
    fn join_known(&mut self, incoming: &[Instance<'tcx>]) {
        match self {
            Self::Unknown => {}
            Self::Known(existing) => {
                for &inst in incoming {
                    if !existing.contains(&inst) {
                        if existing.len() >= MAX_CONST_FN_TARGETS {
                            *self = Self::Unknown;
                            return;
                        }
                        existing.push(inst);
                    }
                }
            }
        }
    }

    fn join_lattice(&mut self, other: &Self) {
        match other {
            Self::Unknown => *self = Self::Unknown,
            Self::Known(fns) => self.join_known(fns),
        }
    }
}

/// Lattice value for known concrete unsized receiver/argument types stored in a MIR local.
#[derive(Debug, Clone)]
pub enum UnsizeLattice<'tcx> {
    Known(Vec<Ty<'tcx>>),
    Unknown,
}

impl<'tcx> UnsizeLattice<'tcx> {
    fn join_known(&mut self, incoming: Ty<'tcx>) {
        match self {
            Self::Unknown => {}
            Self::Known(existing) => {
                if !existing.contains(&incoming) {
                    if existing.len() >= MAX_UNSIZE_TARGETS {
                        *self = Self::Unknown;
                        return;
                    }
                    existing.push(incoming);
                }
            }
        }
    }

    fn join_known_slice(&mut self, incoming: &[Ty<'tcx>]) {
        for &ty in incoming {
            self.join_known(ty);
        }
    }

    fn join_lattice(&mut self, other: &Self) {
        match other {
            Self::Unknown => *self = Self::Unknown,
            Self::Known(tys) => self.join_known_slice(tys),
        }
    }
}

/// Whole-crate sound flow index for:
/// 1. Crate-local non-exported `static AtomicPtr` / `OnceLock` / `OnceCell` storing `fn(...)`
///    (e.g., runtime SIMD dispatch tables like `memchr` / crypto dispatch).
/// 2. Crate-local non-exported struct fields storing `fn(...)` / `Option<fn(...)>` (hand-rolled vtables).
/// 3. Crate-local non-exported struct fields storing `&dyn Trait` / `Box<dyn Trait>`.
///
/// Any unknown write or publicly writable field poisons the entry so resolution stays sound.
#[derive(Debug, Default)]
pub struct CrateIndirectIndex<'tcx> {
    static_fns: FxHashMap<DefId, FnPtrLattice<'tcx>>,
    field_fns: FxHashMap<(DefId, usize), FnPtrLattice<'tcx>>,
    field_unsize: FxHashMap<(DefId, usize), UnsizeLattice<'tcx>>,
}

impl<'tcx> CrateIndirectIndex<'tcx> {
    /// Scan all local statics and MIR bodies once per crate to build sound closed sets.
    pub fn build(tcx: TyCtxt<'tcx>) -> Self {
        let mut index = Self::default();
        let is_bin = tcx.entry_fn(()).is_some();
        let vis = tcx.effective_visibilities(());

        let is_closed_static = |def_id: DefId| -> bool {
            let Some(local_id) = def_id.as_local() else {
                return false;
            };
            is_bin || !vis.is_exported(local_id)
        };

        let is_closed_adt_field = |adt_did: DefId, field_idx: usize| -> bool {
            let Some(local_adt) = adt_did.as_local() else {
                return false;
            };
            if is_bin || !vis.is_exported(local_adt) {
                return true;
            }
            let adt_def = tcx.adt_def(adt_did);
            if !adt_def.is_struct() {
                return false;
            }
            adt_def
                .non_enum_variant()
                .fields
                .iter()
                .nth(field_idx)
                .and_then(|f| f.did.as_local())
                .is_some_and(|f_local| !vis.is_exported(f_local))
        };

        // 1. Seed non-exported local statics from their static initializers (e.g.,
        //    `static FN: AtomicPtr<()> = AtomicPtr::new(detect as *mut ());`).
        for local_def_id in tcx.hir_body_owners() {
            let def_id = local_def_id.to_def_id();
            if !matches!(tcx.def_kind(def_id), DefKind::Static { .. }) || !is_closed_static(def_id) {
                continue;
            }
            if let Ok(alloc) = tcx.eval_static_initializer(def_id) {
                let mut facts = ConstProvenanceFacts::default();
                let mut seen = FxHashSet::default();
                let alloc_ref = alloc.inner();
                for (_, prov) in alloc_ref.provenance().ptrs().iter() {
                    walk_alloc(tcx, prov.alloc_id(), 0, &mut seen, &mut facts);
                }
                if !facts.fn_targets.is_empty() {
                    join_fn_known(&mut index.static_fns, def_id, &facts.fn_targets);
                }
            }
        }

        // 2. Scan every local function/closure MIR body for writes into closed statics & fields.
        let empty = Self::default();
        for local_def_id in tcx.hir_body_owners() {
            let def_id = local_def_id.to_def_id();
            if !tcx.is_mir_available(def_id) {
                continue;
            }
            if !matches!(
                tcx.def_kind(def_id),
                DefKind::Fn | DefKind::AssocFn | DefKind::Closure | DefKind::SyntheticCoroutineBody
            ) {
                continue;
            }
            // `#[derive(Clone)]` only copies existing fields from `&self` into a new `Self`
            // without introducing any new `fn_ptr` or `dyn` concrete types; scanning it with
            // an empty index would spuriously self-poison `#[derive(Clone)]` structs!
            if crate::span::is_from_derive_macro(tcx.def_span(def_id))
                && tcx.def_path_str(def_id).ends_with("::clone")
            {
                continue;
            }
            let args = GenericArgs::identity_for_item(tcx, def_id);
            let instance = Instance::new_raw(def_id, args);
            let typing_env = TypingEnv::non_body_analysis(tcx, def_id);
            let body = tcx.optimized_mir(def_id);
            let local_facts =
                LocalIndirectFacts::compute(body, tcx, instance, typing_env, &[], &empty);

            for (_, bb_data) in mir::traversal::reverse_postorder(body) {
                if bb_data.is_cleanup {
                    continue;
                }
                for stmt in &bb_data.statements {
                    let StatementKind::Assign(assign) = &stmt.kind else {
                        continue;
                    };
                    let (place, rvalue) = &**assign;
                    let span = stmt.source_info.span;

                    // 2a. Aggregate construction: `MyStruct { cb: my_fn, handler: Box::new(x) }`
                    if let Rvalue::Aggregate(kind, fields) = rvalue {
                        if let AggregateKind::Adt(adt_did, _vidx, _, _, _) = **kind {
                            if tcx.adt_def(adt_did).is_struct() {
                                for (fidx, field_op) in fields.iter().enumerate() {
                                    if !is_closed_adt_field(adt_did, fidx) {
                                        continue;
                                    }
                                    let fty = field_op.ty(body, tcx);
                                    let fty = instantiate_ty_local(tcx, instance, typing_env, fty)
                                        .unwrap_or(fty);
                                    record_field_write(
                                        tcx,
                                        instance,
                                        typing_env,
                                        &local_facts,
                                        adt_did,
                                        fidx,
                                        fty,
                                        field_op,
                                        span,
                                        &mut index,
                                    );
                                }
                            }
                        }
                    }

                    // 2b. Direct field assignment: `self.cb = new_fn` / `self.handler = Box::new(x)`
                    if let Some((adt_did, fidx, fty)) =
                        place_field_target(body, tcx, instance, typing_env, place)
                    {
                        if is_closed_adt_field(adt_did, fidx) {
                            match rvalue {
                                Rvalue::Use(op, _) => {
                                    record_field_write(
                                        tcx,
                                        instance,
                                        typing_env,
                                        &local_facts,
                                        adt_did,
                                        fidx,
                                        fty,
                                        op,
                                        span,
                                        &mut index,
                                    );
                                }
                                Rvalue::Cast(
                                    mir::CastKind::PointerCoercion(
                                        ty::adjustment::PointerCoercion::ReifyFnPointer(_)
                                        | ty::adjustment::PointerCoercion::ClosureFnPointer(_),
                                        _,
                                    ),
                                    op,
                                    _,
                                ) => {
                                    let raw_ty = op.ty(body, tcx);
                                    let inst_ty =
                                        instantiate_ty_local(tcx, instance, typing_env, raw_ty)
                                            .unwrap_or(raw_ty);
                                    if let Some(inst) =
                                        resolve_fn_def_instance(tcx, typing_env, inst_ty)
                                    {
                                        join_fn_known(&mut index.field_fns, (adt_did, fidx), &[inst]);
                                    } else {
                                        index
                                            .field_fns
                                            .insert((adt_did, fidx), FnPtrLattice::Unknown);
                                    }
                                }
                                Rvalue::Cast(
                                    mir::CastKind::PointerCoercion(
                                        ty::adjustment::PointerCoercion::Unsize,
                                        _,
                                    ),
                                    op,
                                    _,
                                ) => {
                                    let raw_ty = op.ty(body, tcx);
                                    let src_ty =
                                        instantiate_ty_local(tcx, instance, typing_env, raw_ty)
                                            .unwrap_or(raw_ty);
                                    if !matches!(src_ty.peel_refs().kind(), TyKind::Dynamic(..)) {
                                        join_unsize_known(
                                            &mut index.field_unsize,
                                            (adt_did, fidx),
                                            src_ty,
                                        );
                                    } else {
                                        index
                                            .field_unsize
                                            .insert((adt_did, fidx), UnsizeLattice::Unknown);
                                    }
                                }
                                _ => {
                                    if is_direct_fn_ptr_ty(tcx, fty) {
                                        index
                                            .field_fns
                                            .insert((adt_did, fidx), FnPtrLattice::Unknown);
                                    }
                                    if is_dyn_value_ty(tcx, fty) {
                                        index
                                            .field_unsize
                                            .insert((adt_did, fidx), UnsizeLattice::Unknown);
                                    }
                                }
                            }
                        }
                    }
                }

                // 2c. Writes into local `static AtomicPtr` / `OnceLock` / `OnceCell`
                if let TerminatorKind::Call { func, args, .. } = &bb_data.terminator.kind {
                    if let Some(callee_path) = call_func_def_path(tcx, func) {
                        let is_atomic_ptr = callee_path.contains("AtomicPtr")
                            || callee_path.contains("atomic::Atomic");
                        let is_once_cell =
                            callee_path.contains("OnceLock") || callee_path.contains("OnceCell");
                        let store_arg_idx = if (is_atomic_ptr
                            && (callee_path.ends_with("::store")
                                || callee_path.ends_with("::swap")))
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

                        if let Some(val_idx) = store_arg_idx {
                            if let (Some(target_arg), Some(val_arg)) =
                                (args.first(), args.get(val_idx))
                            {
                                if let Some(static_did) = operand_static_def_id(
                                    tcx,
                                    instance,
                                    typing_env,
                                    &target_arg.node,
                                    &local_facts.static_refs,
                                    bb_data.terminator.source_info.span,
                                ) {
                                    if is_closed_static(static_did) {
                                        if let Some(fns) = operand_const_fns(
                                            tcx,
                                            instance,
                                            typing_env,
                                            &val_arg.node,
                                            &local_facts.fn_targets,
                                            bb_data.terminator.source_info.span,
                                        ) {
                                            if !fns.is_empty() {
                                                join_fn_known(&mut index.static_fns, static_did, &fns);
                                            }
                                        } else if !is_null_or_none_constant(&val_arg.node) {
                                            index
                                                .static_fns
                                                .insert(static_did, FnPtrLattice::Unknown);
                                        }
                                    }
                                }
                            }
                        } else if is_once_cell && callee_path.ends_with("::get_or_init") {
                            if let (Some(target_arg), Some(init_arg)) =
                                (args.first(), args.get(1))
                            {
                                if let Some(static_did) = operand_static_def_id(
                                    tcx,
                                    instance,
                                    typing_env,
                                    &target_arg.node,
                                    &local_facts.static_refs,
                                    bb_data.terminator.source_info.span,
                                ) {
                                    if is_closed_static(static_did) {
                                        let init_ty = init_arg.node.ty(body, tcx);
                                        let init_ty = instantiate_ty_local(
                                            tcx, instance, typing_env, init_ty,
                                        )
                                        .unwrap_or(init_ty);
                                        if let Some(init_inst) =
                                            resolve_fn_def_instance(tcx, typing_env, init_ty)
                                        {
                                            if let Some(ret_fns) =
                                                extract_return_fn_targets(tcx, init_inst, &empty)
                                            {
                                                join_fn_known(
                                                    &mut index.static_fns,
                                                    static_did,
                                                    &ret_fns,
                                                );
                                            } else {
                                                index
                                                    .static_fns
                                                    .insert(static_did, FnPtrLattice::Unknown);
                                            }
                                        } else {
                                            index
                                                .static_fns
                                                .insert(static_did, FnPtrLattice::Unknown);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        index
    }

    pub fn get_static_fns(&self, static_did: DefId) -> Option<&[Instance<'tcx>]> {
        match self.static_fns.get(&static_did) {
            Some(FnPtrLattice::Known(fns)) if !fns.is_empty() => Some(fns.as_slice()),
            _ => None,
        }
    }

    pub fn get_field_fns(&self, adt_did: DefId, field_idx: usize) -> Option<&[Instance<'tcx>]> {
        match self.field_fns.get(&(adt_did, field_idx)) {
            Some(FnPtrLattice::Known(fns)) if !fns.is_empty() => Some(fns.as_slice()),
            _ => None,
        }
    }

    pub fn get_field_unsize(&self, adt_did: DefId, field_idx: usize) -> Option<&[Ty<'tcx>]> {
        match self.field_unsize.get(&(adt_did, field_idx)) {
            Some(UnsizeLattice::Known(tys)) if !tys.is_empty() => Some(tys.as_slice()),
            _ => None,
        }
    }
}

/// Constant provenance facts extracted from evaluating a `mir::Const`.
#[derive(Debug, Default)]
pub struct ConstProvenanceFacts<'tcx> {
    pub fn_targets: Vec<Instance<'tcx>>,
    pub vtable_tys: Vec<Ty<'tcx>>,
}

/// Per-body local dataflow facts for indirect `fn_ptr` resolution and `&dyn Trait` devirtualization.
pub struct LocalIndirectFacts<'tcx> {
    pub fn_targets: FxHashMap<mir::Local, FnPtrLattice<'tcx>>,
    pub unsize_types: FxHashMap<mir::Local, UnsizeLattice<'tcx>>,
    pub static_refs: FxHashMap<mir::Local, DefId>,
    pub tuple_args: FxHashMap<mir::Local, Vec<Operand<'tcx>>>,
}

impl<'tcx> LocalIndirectFacts<'tcx> {
    /// Run a sound 2-pass forward dataflow analysis over `body` seeded with `spec_ctx` and
    /// crate-wide closed static/field flow facts.
    pub fn compute(
        body: &Body<'tcx>,
        tcx: TyCtxt<'tcx>,
        caller_instance: Instance<'tcx>,
        typing_env: TypingEnv<'tcx>,
        spec_ctx: &[(usize, ParamSpec<'tcx>)],
        crate_index: &CrateIndirectIndex<'tcx>,
    ) -> Self {
        let mut fn_targets: FxHashMap<mir::Local, FnPtrLattice<'tcx>> = FxHashMap::default();
        let mut unsize_types: FxHashMap<mir::Local, UnsizeLattice<'tcx>> = FxHashMap::default();
        let mut static_refs: FxHashMap<mir::Local, DefId> = FxHashMap::default();
        let mut tuple_args: FxHashMap<mir::Local, Vec<Operand<'tcx>>> = FxHashMap::default();

        // Seed specialized parameters; all other formal parameters start as `Unknown`.
        for param_idx in 1..=body.arg_count {
            let local = mir::Local::from_usize(param_idx);
            fn_targets.insert(local, FnPtrLattice::Unknown);
            unsize_types.insert(local, UnsizeLattice::Unknown);
        }
        for (param_idx, spec) in spec_ctx {
            let local = mir::Local::from_usize(*param_idx);
            match spec {
                ParamSpec::UnsizeConcrete(ty) => {
                    unsize_types.insert(local, UnsizeLattice::Known(vec![*ty]));
                }
                ParamSpec::ConstFns(fns) => {
                    fn_targets.insert(local, FnPtrLattice::Known(fns.clone()));
                }
            }
        }

        // Two passes in reverse-postorder propagate through loop-carried iterators
        // (e.g., `for descriptor in &DESCRIPTORS`).
        for _pass in 0..2 {
            for (_, bb_data) in mir::traversal::reverse_postorder(body) {
                if bb_data.is_cleanup {
                    continue;
                }
                for stmt in &bb_data.statements {
                    let StatementKind::Assign(assign) = &stmt.kind else {
                        continue;
                    };
                    let (place, rvalue) = &**assign;
                    if !place.projection.is_empty() {
                        // Mutating a field of a local invalidates any immutable-const-table assumption.
                        fn_targets.insert(place.local, FnPtrLattice::Unknown);
                        continue;
                    }

                    let span = stmt.source_info.span;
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
                            let raw_ty = op.ty(body, tcx);
                            let inst_ty =
                                instantiate_ty_local(tcx, caller_instance, typing_env, raw_ty)
                                    .unwrap_or(raw_ty);
                            if let Some(inst) = resolve_fn_def_instance(tcx, typing_env, inst_ty) {
                                join_fn_known(&mut fn_targets, place.local, &[inst]);
                            } else {
                                fn_targets.insert(place.local, FnPtrLattice::Unknown);
                            }
                            unsize_types.insert(place.local, UnsizeLattice::Unknown);
                        }
                        Rvalue::Cast(
                            mir::CastKind::FnPtrToPtr
                            | mir::CastKind::PtrToPtr
                            | mir::CastKind::Transmute
                            | mir::CastKind::PointerExposeProvenance
                            | mir::CastKind::PointerWithExposedProvenance,
                            op,
                            _,
                        ) => {
                            match op {
                                Operand::Copy(src) | Operand::Move(src) => {
                                    if let Some(src_lat) = fn_targets.get(&src.local).cloned() {
                                        join_fn_lattice(&mut fn_targets, place.local, &src_lat);
                                    } else {
                                        fn_targets.insert(place.local, FnPtrLattice::Unknown);
                                    }
                                    if let Some(&sdid) = static_refs.get(&src.local) {
                                        static_refs.insert(place.local, sdid);
                                    }
                                    if let Some(src_unsize) = unsize_types.get(&src.local).cloned() {
                                        join_unsize_lattice(
                                            &mut unsize_types,
                                            place.local,
                                            &src_unsize,
                                        );
                                    }
                                }
                                Operand::Constant(c) => {
                                    let facts = extract_const_provenance_facts(
                                        tcx,
                                        caller_instance,
                                        typing_env,
                                        c.const_,
                                        span,
                                    );
                                    if !facts.fn_targets.is_empty() {
                                        join_fn_known(
                                            &mut fn_targets,
                                            place.local,
                                            &facts.fn_targets,
                                        );
                                    } else {
                                        fn_targets.insert(place.local, FnPtrLattice::Unknown);
                                    }
                                    unsize_types.insert(place.local, UnsizeLattice::Unknown);
                                }
                                _ => {
                                    fn_targets.insert(place.local, FnPtrLattice::Unknown);
                                    unsize_types.insert(place.local, UnsizeLattice::Unknown);
                                }
                            }
                        }
                        Rvalue::Cast(
                            mir::CastKind::PointerCoercion(
                                ty::adjustment::PointerCoercion::Unsize,
                                _,
                            ),
                            op,
                            _,
                        ) => {
                            let raw_ty = op.ty(body, tcx);
                            let src_ty =
                                instantiate_ty_local(tcx, caller_instance, typing_env, raw_ty)
                                    .unwrap_or(raw_ty);
                            if !matches!(src_ty.peel_refs().kind(), TyKind::Dynamic(..)) {
                                join_unsize_known(&mut unsize_types, place.local, src_ty);
                            } else {
                                unsize_types.insert(place.local, UnsizeLattice::Unknown);
                            }

                            // Also preserve `const` fn-table provenance across `&[T; N]` -> `&[T]` unsizing!
                            match op {
                                Operand::Copy(src) | Operand::Move(src) => {
                                    if let Some(src_lat) = fn_targets.get(&src.local).cloned() {
                                        join_fn_lattice(&mut fn_targets, place.local, &src_lat);
                                    } else {
                                        fn_targets.insert(place.local, FnPtrLattice::Unknown);
                                    }
                                }
                                Operand::Constant(c) => {
                                    let facts = extract_const_provenance_facts(
                                        tcx,
                                        caller_instance,
                                        typing_env,
                                        c.const_,
                                        span,
                                    );
                                    if !facts.fn_targets.is_empty() {
                                        join_fn_known(
                                            &mut fn_targets,
                                            place.local,
                                            &facts.fn_targets,
                                        );
                                    } else {
                                        fn_targets.insert(place.local, FnPtrLattice::Unknown);
                                    }
                                }
                                _ => {
                                    fn_targets.insert(place.local, FnPtrLattice::Unknown);
                                }
                            }
                        }
                        Rvalue::Use(Operand::Constant(c), _) => {
                            if let Some(sdid) = extract_static_def_id(
                                tcx,
                                caller_instance,
                                typing_env,
                                c.const_,
                                span,
                            ) {
                                static_refs.insert(place.local, sdid);
                            }
                            let facts = extract_const_provenance_facts(
                                tcx,
                                caller_instance,
                                typing_env,
                                c.const_,
                                span,
                            );
                            if !facts.fn_targets.is_empty() {
                                join_fn_known(&mut fn_targets, place.local, &facts.fn_targets);
                            } else {
                                fn_targets.insert(place.local, FnPtrLattice::Unknown);
                            }
                            if facts.vtable_tys.len() == 1 {
                                join_unsize_known(
                                    &mut unsize_types,
                                    place.local,
                                    facts.vtable_tys[0],
                                );
                            } else {
                                unsize_types.insert(place.local, UnsizeLattice::Unknown);
                            }
                        }
                        Rvalue::Use(Operand::Copy(src) | Operand::Move(src), _)
                        | Rvalue::Ref(_, _, src)
                        | Rvalue::CopyForDeref(src)
                        | Rvalue::RawPtr(_, src) => {
                            if let Some(&sdid) = static_refs.get(&src.local) {
                                static_refs.insert(place.local, sdid);
                            }

                            // Check crate-wide closed struct-field flow facts when reading a field!
                            let mut resolved_fn_from_field = false;
                            let mut resolved_unsize_from_field = false;
                            if let Some((adt_did, fidx, fty)) = place_field_target(
                                body,
                                tcx,
                                caller_instance,
                                typing_env,
                                src,
                            ) {
                                if let Some(field_fns) = crate_index.get_field_fns(adt_did, fidx) {
                                    join_fn_known(&mut fn_targets, place.local, field_fns);
                                    resolved_fn_from_field = true;
                                }
                                if let Some(field_tys) = crate_index.get_field_unsize(adt_did, fidx)
                                {
                                    join_unsize_known_slice(
                                        &mut unsize_types,
                                        place.local,
                                        field_tys,
                                    );
                                    resolved_unsize_from_field = true;
                                }
                                // Propagate specialized `Formatter` (or wrapper struct) `unsize_types`
                                // into its `&mut dyn fmt::Write` / `&dyn Trait` field!
                                if !resolved_unsize_from_field && is_dyn_value_ty(tcx, fty) {
                                    if let Some(src_unsize) = unsize_types.get(&src.local).cloned()
                                    {
                                        join_unsize_lattice(
                                            &mut unsize_types,
                                            place.local,
                                            &src_unsize,
                                        );
                                        resolved_unsize_from_field = true;
                                    }
                                }
                            }

                            if !resolved_fn_from_field {
                                if let Some(src_lat) = fn_targets.get(&src.local).cloned() {
                                    join_fn_lattice(&mut fn_targets, place.local, &src_lat);
                                }
                            }

                            if !resolved_unsize_from_field {
                                let simple_proj = src.projection.is_empty()
                                    || matches!(
                                        src.projection.as_slice(),
                                        [mir::ProjectionElem::Deref]
                                    );
                                if simple_proj {
                                    if let Some(src_unsize) = unsize_types.get(&src.local).cloned()
                                    {
                                        join_unsize_lattice(
                                            &mut unsize_types,
                                            place.local,
                                            &src_unsize,
                                        );
                                    }
                                } else {
                                    unsize_types.insert(place.local, UnsizeLattice::Unknown);
                                }
                            }
                        }
                        Rvalue::Aggregate(kind, fields) => match **kind {
                            AggregateKind::Tuple => {
                                tuple_args.insert(place.local, fields.iter().cloned().collect());
                                fn_targets.insert(place.local, FnPtrLattice::Unknown);
                                unsize_types.insert(place.local, UnsizeLattice::Unknown);
                            }
                            AggregateKind::Adt(adt_did, _, _, _, _) => {
                                // Propagate `unsize_types` / `fn_targets` through `Option::Some(x)`
                                // and `core::fmt::Formatter` construction!
                                let adt_path = tcx.def_path_str(adt_did);
                                let mut got_unsize = false;
                                let mut got_fn = false;
                                if adt_path.ends_with("::Option")
                                    || adt_path.ends_with("::Formatter")
                                {
                                    for field_op in fields.iter() {
                                        if let Operand::Copy(p) | Operand::Move(p) = field_op {
                                            if let Some(u) = unsize_types.get(&p.local).cloned() {
                                                if matches!(u, UnsizeLattice::Known(_)) {
                                                    join_unsize_lattice(
                                                        &mut unsize_types,
                                                        place.local,
                                                        &u,
                                                    );
                                                    got_unsize = true;
                                                }
                                            }
                                            if let Some(f) = fn_targets.get(&p.local).cloned() {
                                                if matches!(f, FnPtrLattice::Known(_)) {
                                                    join_fn_lattice(&mut fn_targets, place.local, &f);
                                                    got_fn = true;
                                                }
                                            }
                                        }
                                    }
                                }
                                if !got_fn {
                                    fn_targets.insert(place.local, FnPtrLattice::Unknown);
                                }
                                if !got_unsize {
                                    unsize_types.insert(place.local, UnsizeLattice::Unknown);
                                }
                            }
                            _ => {
                                fn_targets.insert(place.local, FnPtrLattice::Unknown);
                                unsize_types.insert(place.local, UnsizeLattice::Unknown);
                            }
                        },
                        _ => {
                            fn_targets.insert(place.local, FnPtrLattice::Unknown);
                            unsize_types.insert(place.local, UnsizeLattice::Unknown);
                        }
                    }
                }

                // Propagate `const` table fn-ptr provenances, `AtomicPtr`/`OnceLock` static loads,
                // and `Formatter::new` unsized writers across terminator calls!
                if let TerminatorKind::Call {
                    func,
                    args,
                    destination,
                    ..
                } = &bb_data.terminator.kind
                {
                    let mut propagated_fn = false;
                    let mut propagated_unsize = false;
                    if destination.projection.is_empty() {
                        if let Some(callee_path) = call_func_def_path(tcx, func) {
                            let call_span = bb_data.terminator.source_info.span;
                            // 1. `AtomicPtr::load/swap`, `OnceLock::get/get_or_init`, `OnceCell::get`
                            let is_atomic_ptr = callee_path.contains("AtomicPtr")
                            || callee_path.contains("atomic::Atomic");
                            let is_once_cell = callee_path.contains("OnceLock")
                                || callee_path.contains("OnceCell");
                            if (is_atomic_ptr
                                && (callee_path.ends_with("::load")
                                    || callee_path.ends_with("::swap")))
                                || (is_once_cell
                                    && (callee_path.ends_with("::get")
                                        || callee_path.ends_with("::get_or_init")))
                            {
                                if let Some(arg0) = args.first() {
                                    if let Some(sdid) = operand_static_def_id(
                                        tcx,
                                        caller_instance,
                                        typing_env,
                                        &arg0.node,
                                        &static_refs,
                                        call_span,
                                    ) {
                                        if let Some(sfns) = crate_index.get_static_fns(sdid) {
                                            join_fn_known(
                                                &mut fn_targets,
                                                destination.local,
                                                sfns,
                                            );
                                            propagated_fn = true;
                                        }
                                    }
                                }
                            }
                            // 2. `core::fmt::Formatter::new` (forwards concrete `&mut dyn fmt::Write`)
                            if callee_path.ends_with("::Formatter::new")
                                || callee_path.ends_with("::Formatter::new_v1")
                            {
                                if let Some(arg0) = args.first() {
                                    if let Some(u) = match &arg0.node {
                                        Operand::Copy(p) | Operand::Move(p) => {
                                            unsize_types.get(&p.local).cloned()
                                        }
                                        _ => None,
                                    } {
                                        if matches!(u, UnsizeLattice::Known(_)) {
                                            join_unsize_lattice(
                                                &mut unsize_types,
                                                destination.local,
                                                &u,
                                            );
                                            propagated_unsize = true;
                                        }
                                    }
                                }
                            }
                            // 3. Slice/array/Option iterators, accessors & `transmute`
                            if !propagated_fn
                                && (is_const_table_forwarding_call(&callee_path)
                                    || callee_path.ends_with("::transmute"))
                            {
                                if let Some(arg0) = args.first() {
                                    if let Some(fns) = operand_const_fns(
                                        tcx,
                                        caller_instance,
                                        typing_env,
                                        &arg0.node,
                                        &fn_targets,
                                        call_span,
                                    ) {
                                        join_fn_known(&mut fn_targets, destination.local, &fns);
                                        propagated_fn = true;
                                    }
                                }
                            }
                            // 4. `Option::unwrap` / `as_ref` / `as_mut` / `deref` forwarding unsize
                            if !propagated_unsize
                                && (callee_path.ends_with("::deref")
                                    || callee_path.ends_with("::deref_mut")
                                    || callee_path.ends_with("::as_ref")
                                    || callee_path.ends_with("::as_mut")
                                    || callee_path.ends_with("::unwrap"))
                            {
                                if let Some(arg0) = args.first() {
                                    if let Operand::Copy(p) | Operand::Move(p) = &arg0.node {
                                        if let Some(u) = unsize_types.get(&p.local).cloned() {
                                            if matches!(u, UnsizeLattice::Known(_)) {
                                                join_unsize_lattice(
                                                    &mut unsize_types,
                                                    destination.local,
                                                    &u,
                                                );
                                                propagated_unsize = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !propagated_fn && destination.projection.is_empty() {
                        fn_targets.insert(destination.local, FnPtrLattice::Unknown);
                    }
                    if !propagated_unsize && destination.projection.is_empty() {
                        unsize_types.insert(destination.local, UnsizeLattice::Unknown);
                    }
                }
            }
        }

        Self {
            fn_targets,
            unsize_types,
            static_refs,
            tuple_args,
        }
    }

    /// Look up known single concrete unsized type for a local (for 1-CFA specialization).
    pub fn get_unsize(&self, local: mir::Local) -> Option<Ty<'tcx>> {
        match self.unsize_types.get(&local) {
            Some(UnsizeLattice::Known(tys)) if tys.len() == 1 => Some(tys[0]),
            _ => None,
        }
    }

    /// Look up known closed set of concrete unsized types for a local (supports both single-type
    /// 1-CFA/local unsizing and multi-type private struct fields).
    pub fn get_unsize_set(&self, local: mir::Local) -> Option<&[Ty<'tcx>]> {
        match self.unsize_types.get(&local) {
            Some(UnsizeLattice::Known(tys)) if !tys.is_empty() => Some(tys.as_slice()),
            _ => None,
        }
    }

    /// Look up known closed set of concrete callable instances for a place (local or projected field).
    pub fn get_fn_targets(&self, place: &Place<'tcx>) -> Option<&[Instance<'tcx>]> {
        match self.fn_targets.get(&place.local) {
            Some(FnPtrLattice::Known(fns)) if !fns.is_empty() => Some(fns.as_slice()),
            _ => None,
        }
    }
}

/// Extract `GlobalAlloc::Function` instances and `GlobalAlloc::VTable` concrete types
/// reachable from a `mir::Const`.
pub fn extract_const_provenance_facts<'tcx>(
    tcx: TyCtxt<'tcx>,
    caller_instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    raw_const: mir::Const<'tcx>,
    span: Span,
) -> ConstProvenanceFacts<'tcx> {
    let mut facts = ConstProvenanceFacts::default();
    let instantiated = caller_instance
        .try_instantiate_mir_and_normalize_erasing_regions(
            tcx,
            typing_env,
            EarlyBinder::bind(tcx, raw_const),
        )
        .unwrap_or(raw_const);

    if instantiated.has_param()
        || instantiated.has_escaping_bound_vars()
        || instantiated.has_placeholders()
        || instantiated.references_error()
    {
        return facts;
    }

    let Ok(val) = instantiated.eval(tcx, typing_env, span) else {
        return facts;
    };

    let mut visited = FxHashSet::default();
    match val {
        ConstValue::Scalar(Scalar::Ptr(ptr, _)) => {
            walk_alloc(
                tcx,
                ptr.provenance.alloc_id(),
                0,
                &mut visited,
                &mut facts,
            );
        }
        ConstValue::Slice { alloc_id, .. } | ConstValue::Indirect { alloc_id, .. } => {
            walk_alloc(tcx, alloc_id, 0, &mut visited, &mut facts);
        }
        ConstValue::Scalar(Scalar::Int(_)) | ConstValue::ZeroSized => {}
    }

    facts
}

fn walk_alloc<'tcx>(
    tcx: TyCtxt<'tcx>,
    alloc_id: AllocId,
    depth: usize,
    visited: &mut FxHashSet<AllocId>,
    facts: &mut ConstProvenanceFacts<'tcx>,
) {
    if depth > MAX_ALLOC_WALK_DEPTH
        || !visited.insert(alloc_id)
        || facts.fn_targets.len() >= MAX_CONST_FN_TARGETS
    {
        return;
    }

    match tcx.global_alloc(alloc_id) {
        GlobalAlloc::Function { instance } => {
            if !facts.fn_targets.contains(&instance) {
                facts.fn_targets.push(instance);
            }
        }
        GlobalAlloc::VTable(ty, _) => {
            if facts.vtable_tys.len() < 8 && !facts.vtable_tys.contains(&ty) {
                facts.vtable_tys.push(ty);
            }
        }
        GlobalAlloc::Memory(mem) => {
            for (_, prov) in mem.inner().provenance().ptrs().iter() {
                walk_alloc(tcx, prov.alloc_id(), depth + 1, visited, facts);
            }
        }
        GlobalAlloc::Static(def_id) => {
            if !tcx.is_foreign_item(def_id) && !tcx.is_thread_local_static(def_id) {
                if let Ok(mem) = tcx.eval_static_initializer(def_id) {
                    for (_, prov) in mem.inner().provenance().ptrs().iter() {
                        walk_alloc(tcx, prov.alloc_id(), depth + 1, visited, facts);
                    }
                }
            }
        }
        GlobalAlloc::TypeId { .. } => {}
    }
}

/// Filter candidate instances extracted from a `const` allocation so they structurally match
/// the `TyKind::FnPtr` call signature (arity + top-level input/output shape).
pub fn filter_compatible_fn_targets<'tcx>(
    tcx: TyCtxt<'tcx>,
    candidates: &[Instance<'tcx>],
    call_sig: PolyFnSig<'tcx>,
) -> Vec<Instance<'tcx>> {
    let expected = call_sig.skip_binder();
    let expected_inputs = expected.inputs();
    let expected_output = expected.output();

    let mut matched = Vec::new();
    for &cand in candidates {
        if matches!(cand.def, ty::InstanceKind::Virtual(_, _)) {
            continue;
        }
        let cand_ty = cand.ty(tcx, TypingEnv::fully_monomorphized());
        // Closure-to-fn-ptr coercions are represented in `GlobalAlloc::Function` as
        // `Shim(ClosureOnce { call_once, closure })` whose `cand_ty` is `FnOnce::call_once`
        // with `args[0] = TyKind::Closure(_, cargs)`. Check the closure's own unpacked signature!
        let closure_args_opt = match cand_ty.kind() {
            TyKind::Closure(_, cargs) => Some(*cargs),
            TyKind::FnDef(_, _) => cand.args.types().next().and_then(|t| match t.kind() {
                TyKind::Closure(_, cargs) => Some(*cargs),
                _ => None,
            }),
            _ => None,
        };

        let sig_match = if let Some(cargs) = closure_args_opt {
            let csig = cargs.as_closure().sig().skip_binder();
            let inputs_match = match csig.inputs().first().map(|t| t.kind()) {
                Some(TyKind::Tuple(elems)) => {
                    elems.len() == expected_inputs.len()
                        && elems
                            .iter()
                            .zip(expected_inputs.iter())
                            .all(|(a, &b)| types_structurally_compatible(a, b))
                }
                _ => {
                    csig.inputs().len() == expected_inputs.len()
                        && csig
                            .inputs()
                            .iter()
                            .zip(expected_inputs.iter())
                            .all(|(&a, &b)| types_structurally_compatible(a, b))
                }
            };
            inputs_match && types_structurally_compatible(csig.output(), expected_output)
        } else if cand_ty.is_fn() {
            let cand_sig = cand_ty.fn_sig(tcx).skip_binder();
            cand_sig.inputs().len() == expected_inputs.len()
                && cand_sig
                    .inputs()
                    .iter()
                    .zip(expected_inputs.iter())
                    .all(|(&a, &b)| types_structurally_compatible(a, b))
                && types_structurally_compatible(cand_sig.output(), expected_output)
        } else {
            false
        };

        if sig_match {
            matched.push(cand);
        }
    }
    matched
}

fn types_structurally_compatible<'tcx>(a: Ty<'tcx>, b: Ty<'tcx>) -> bool {
    if a == b {
        return true;
    }
    match (a.kind(), b.kind()) {
        // Conservatively accept unresolved generic params / aliases / infer vars
        (TyKind::Param(_) | TyKind::Alias(..) | TyKind::Infer(_), _)
        | (_, TyKind::Param(_) | TyKind::Alias(..) | TyKind::Infer(_)) => true,
        (TyKind::Bool, TyKind::Bool)
        | (TyKind::Char, TyKind::Char)
        | (TyKind::Str, TyKind::Str)
        | (TyKind::Never, TyKind::Never) => true,
        (TyKind::Int(x), TyKind::Int(y)) => x == y,
        (TyKind::Uint(x), TyKind::Uint(y)) => x == y,
        (TyKind::Float(x), TyKind::Float(y)) => x == y,
        (TyKind::Ref(_, t1, m1), TyKind::Ref(_, t2, m2)) => {
            m1 == m2 && types_structurally_compatible(*t1, *t2)
        }
        (TyKind::RawPtr(t1, m1), TyKind::RawPtr(t2, m2)) => {
            m1 == m2 && types_structurally_compatible(*t1, *t2)
        }
        (TyKind::Slice(t1), TyKind::Slice(t2)) => types_structurally_compatible(*t1, *t2),
        (TyKind::Array(t1, _), TyKind::Array(t2, _)) => types_structurally_compatible(*t1, *t2),
        (TyKind::Tuple(l1), TyKind::Tuple(l2)) => {
            l1.len() == l2.len()
                && l1
                    .iter()
                    .zip(l2.iter())
                    .all(|(x, y)| types_structurally_compatible(x, y))
        }
        (TyKind::Adt(d1, _), TyKind::Adt(d2, _)) => d1.did() == d2.did(),
        (TyKind::FnPtr(..), TyKind::FnPtr(..)) => true,
        (TyKind::Dynamic(..), TyKind::Dynamic(..)) => true,
        _ => false,
    }
}

/// Build a 1-CFA `SpecContext` for a callee invocation when any call-site argument carries
/// a concrete unsized type (`&dyn Trait` / `&mut dyn FnMut`) or a known closed set of `fn_ptr`s
/// (including `&'static LocalKey<T>` or `ReifyFnPointer`) matching a callee formal parameter
/// that can benefit from specialization.
#[allow(clippy::too_many_arguments)]
pub fn build_call_spec_context<'tcx>(
    tcx: TyCtxt<'tcx>,
    caller_instance: Instance<'tcx>,
    caller_env: TypingEnv<'tcx>,
    callee_inst: Instance<'tcx>,
    callee_env: TypingEnv<'tcx>,
    callee_body: &Body<'tcx>,
    args: &[Spanned<Operand<'tcx>>],
    facts: &LocalIndirectFacts<'tcx>,
    call_span: Span,
) -> SpecContext<'tcx> {
    let mut specs = SpecContext::new();
    let is_closure_call = matches!(
        tcx.def_kind(callee_inst.def_id()),
        rustc_hir::def::DefKind::Closure
    );

    if is_closure_call && args.len() == 2 {
        // Closure invocation via `Fn::call(&c, (a, b, ...))`: unpack tuple elements onto params 2..=N.
        if let Operand::Copy(p) | Operand::Move(p) = &args[1].node {
            if p.projection.is_empty() {
                if let Some(tuple_elems) = facts.tuple_args.get(&p.local) {
                    for (idx, elem_op) in tuple_elems.iter().enumerate() {
                        let param_idx = idx + 2;
                        if param_idx <= callee_body.arg_count {
                            maybe_push_param_spec(
                                tcx,
                                caller_instance,
                                caller_env,
                                callee_inst,
                                callee_env,
                                callee_body,
                                param_idx,
                                elem_op,
                                facts,
                                call_span,
                                &mut specs,
                            );
                        }
                    }
                }
            }
        }
        return specs;
    }

    for (idx, arg) in args.iter().enumerate() {
        let param_idx = idx + 1;
        if param_idx > callee_body.arg_count {
            break;
        }
        maybe_push_param_spec(
            tcx,
            caller_instance,
            caller_env,
            callee_inst,
            callee_env,
            callee_body,
            param_idx,
            &arg.node,
            facts,
            call_span,
            &mut specs,
        );
    }

    specs
}

#[allow(clippy::too_many_arguments)]
fn maybe_push_param_spec<'tcx>(
    tcx: TyCtxt<'tcx>,
    caller_instance: Instance<'tcx>,
    caller_env: TypingEnv<'tcx>,
    callee_inst: Instance<'tcx>,
    callee_env: TypingEnv<'tcx>,
    callee_body: &Body<'tcx>,
    param_idx: usize,
    arg_op: &Operand<'tcx>,
    facts: &LocalIndirectFacts<'tcx>,
    call_span: Span,
    specs: &mut SpecContext<'tcx>,
) {
    let raw_param_ty = callee_body.local_decls[mir::Local::from_usize(param_idx)].ty;
    let param_ty =
        instantiate_ty_local(tcx, callee_inst, callee_env, raw_param_ty).unwrap_or(raw_param_ty);

    // 1. Check for `&dyn Trait` / `&mut dyn FnMut` / `Box<dyn Trait>` argument devirtualization
    if is_dyn_param(tcx, param_ty) {
        if let Some(concrete_ty) =
            operand_unsize_ty(tcx, caller_instance, caller_env, arg_op, facts, call_span)
        {
            specs.push((param_idx, ParamSpec::UnsizeConcrete(concrete_ty)));
            return;
        }
    }

    // 2. Check for `fn(...)` pointer or `&'static LocalKey<T>` / const-table argument specialization
    if ty_may_hold_fn_ptr(tcx, param_ty) {
        if let Some(fns) = operand_const_fns(
            tcx,
            caller_instance,
            caller_env,
            arg_op,
            &facts.fn_targets,
            call_span,
        ) {
            if !fns.is_empty() {
                specs.push((param_idx, ParamSpec::ConstFns(fns)));
            }
        }
    }
}

/// Format a deterministic suffix for a `SpecContext` so specialized graph nodes have unique keys.
pub fn format_spec_suffix<'tcx>(tcx: TyCtxt<'tcx>, spec_ctx: &[(usize, ParamSpec<'tcx>)]) -> String {
    use std::fmt::Write;
    if spec_ctx.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(16 + spec_ctx.len() * 32);
    out.push_str(" [spec:");
    for (part_idx, (idx, spec)) in spec_ctx.iter().enumerate() {
        if part_idx > 0 {
            out.push(';');
        }
        match spec {
            ParamSpec::UnsizeConcrete(ty) => {
                let _ = write!(out, "p{idx}=dyn:{ty}");
            }
            ParamSpec::ConstFns(fns) => {
                let _ = write!(out, "p{idx}=fn:[");
                for (fn_idx, inst) in fns.iter().take(4).enumerate() {
                    if fn_idx > 0 {
                        out.push(',');
                    }
                    let _ = write!(out, "{}", tcx.def_path_str_with_args(inst.def_id(), inst.args));
                }
                let _ = write!(out, ";{}]", fns.len());
            }
        }
    }
    out.push(']');
    out
}

fn is_dyn_param<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    let inner = ty.peel_refs();
    if matches!(inner.kind(), TyKind::Dynamic(..)) {
        return true;
    }
    if let TyKind::Adt(adt, args) = inner.kind() {
        if adt.is_box() {
            if let Some(t) = args.types().next() {
                return matches!(t.kind(), TyKind::Dynamic(..));
            }
        }
        let path = tcx.def_path_str(adt.did());
        if path.ends_with("::Formatter") {
            return true;
        }
        if path.ends_with("::Option") {
            if let Some(t) = args.types().next() {
                return is_dyn_param(tcx, t);
            }
        }
    }
    false
}

fn ty_may_hold_fn_ptr<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    ty_may_hold_fn_ptr_depth(tcx, ty, 0)
}

fn ty_may_hold_fn_ptr_depth<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>, depth: usize) -> bool {
    if depth > 2 {
        return false;
    }
    let inner = ty.peel_refs();
    match inner.kind() {
        TyKind::FnPtr(..) => true,
        TyKind::Slice(_) | TyKind::Array(..) => true,
        TyKind::Adt(adt, args) => {
            let path = tcx.def_path_str(adt.did());
            if path.ends_with("::LocalKey") {
                return true;
            }
            if path.ends_with("::Option") {
                if let Some(t) = args.types().next() {
                    return ty_may_hold_fn_ptr_depth(tcx, t, depth + 1);
                }
            }
            if adt.is_struct() {
                for field in adt.all_fields() {
                    let fty = tcx.type_of(field.did).skip_binder();
                    if ty_may_hold_fn_ptr_depth(tcx, fty, depth + 1) {
                        return true;
                    }
                }
            }
            false
        }
        _ => false,
    }
}

fn operand_unsize_ty<'tcx>(
    tcx: TyCtxt<'tcx>,
    caller_instance: Instance<'tcx>,
    caller_env: TypingEnv<'tcx>,
    op: &Operand<'tcx>,
    facts: &LocalIndirectFacts<'tcx>,
    span: Span,
) -> Option<Ty<'tcx>> {
    match op {
        Operand::Copy(p) | Operand::Move(p) if p.projection.is_empty() => facts.get_unsize(p.local),
        Operand::Constant(c) => {
            let f = extract_const_provenance_facts(tcx, caller_instance, caller_env, c.const_, span);
            if f.vtable_tys.len() == 1 {
                Some(f.vtable_tys[0])
            } else {
                None
            }
        }
        _ => None,
    }
}

fn operand_const_fns<'tcx>(
    tcx: TyCtxt<'tcx>,
    caller_instance: Instance<'tcx>,
    caller_env: TypingEnv<'tcx>,
    op: &Operand<'tcx>,
    fn_targets: &FxHashMap<mir::Local, FnPtrLattice<'tcx>>,
    span: Span,
) -> Option<Vec<Instance<'tcx>>> {
    match op {
        Operand::Copy(p) | Operand::Move(p) => match fn_targets.get(&p.local) {
            Some(FnPtrLattice::Known(fns)) if !fns.is_empty() => Some(fns.clone()),
            _ => None,
        },
        Operand::Constant(c) => {
            let f = extract_const_provenance_facts(tcx, caller_instance, caller_env, c.const_, span);
            if f.fn_targets.is_empty() {
                None
            } else {
                Some(f.fn_targets)
            }
        }
        _ => None,
    }
}

fn resolve_fn_def_instance<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Option<Instance<'tcx>> {
    match ty.kind() {
        TyKind::FnDef(def_id, args_binder) => {
            let args = args_binder.skip_binder();
            let env = if !args.has_param() {
                TypingEnv::fully_monomorphized()
            } else {
                typing_env
            };
            if let Ok(Some(inst)) = Instance::try_resolve(tcx, env, *def_id, args) {
                if !matches!(inst.def, ty::InstanceKind::Virtual(_, _)) {
                    return Some(inst);
                }
            }
        }
        TyKind::Closure(def_id, args) => {
            return Some(Instance::new_raw(*def_id, *args));
        }
        _ => {}
    }
    None
}

fn instantiate_ty_local<'tcx>(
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

fn call_func_def_path<'tcx>(tcx: TyCtxt<'tcx>, func: &Operand<'tcx>) -> Option<String> {
    if let Operand::Constant(c) = func {
        if let TyKind::FnDef(def_id, _) = c.const_.ty().kind() {
            return Some(tcx.def_path_str(*def_id));
        }
    }
    None
}

fn is_const_table_forwarding_call(def_path: &str) -> bool {
    def_path.ends_with("::into_iter")
        || def_path.ends_with("::iter")
        || def_path.ends_with("::next")
        || def_path.ends_with("::get")
        || def_path.ends_with("::first")
        || def_path.ends_with("::last")
        || def_path.ends_with("::index")
        || def_path.ends_with("::as_slice")
        || def_path.ends_with("::deref")
        || def_path.ends_with("::copied")
        || def_path.ends_with("::cloned")
}

fn join_fn_known<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, FnPtrLattice<'tcx>>,
    key: K,
    fns: &[Instance<'tcx>],
) {
    map.entry(key)
        .and_modify(|e| e.join_known(fns))
        .or_insert_with(|| FnPtrLattice::Known(fns.to_vec()));
}

fn join_fn_lattice<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, FnPtrLattice<'tcx>>,
    key: K,
    other: &FnPtrLattice<'tcx>,
) {
    map.entry(key)
        .and_modify(|e| e.join_lattice(other))
        .or_insert_with(|| other.clone());
}

fn join_unsize_known<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, UnsizeLattice<'tcx>>,
    key: K,
    ty: Ty<'tcx>,
) {
    map.entry(key)
        .and_modify(|e| e.join_known(ty))
        .or_insert_with(|| UnsizeLattice::Known(vec![ty]));
}

fn join_unsize_known_slice<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, UnsizeLattice<'tcx>>,
    key: K,
    tys: &[Ty<'tcx>],
) {
    map.entry(key)
        .and_modify(|e| e.join_known_slice(tys))
        .or_insert_with(|| {
            if tys.len() > MAX_UNSIZE_TARGETS {
                UnsizeLattice::Unknown
            } else {
                UnsizeLattice::Known(tys.to_vec())
            }
        });
}

fn join_unsize_lattice<'tcx, K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, UnsizeLattice<'tcx>>,
    key: K,
    other: &UnsizeLattice<'tcx>,
) {
    map.entry(key)
        .and_modify(|e| e.join_lattice(other))
        .or_insert_with(|| other.clone());
}

fn is_direct_fn_ptr_ty<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    let inner = ty.peel_refs();
    match inner.kind() {
        TyKind::FnPtr(..) => true,
        TyKind::Adt(adt, args) if tcx.def_path_str(adt.did()).ends_with("::Option") => args
            .types()
            .next()
            .is_some_and(|t| matches!(t.peel_refs().kind(), TyKind::FnPtr(..))),
        _ => false,
    }
}

fn is_dyn_value_ty<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    let inner = ty.peel_refs();
    match inner.kind() {
        TyKind::Dynamic(..) => true,
        TyKind::Adt(adt, args) => {
            if adt.is_box() {
                return args
                    .types()
                    .next()
                    .is_some_and(|t| matches!(t.kind(), TyKind::Dynamic(..)));
            }
            if tcx.def_path_str(adt.did()).ends_with("::Option") {
                return args.types().next().is_some_and(|t| is_dyn_value_ty(tcx, t));
            }
            false
        }
        _ => false,
    }
}

fn is_null_or_none_constant(op: &Operand<'_>) -> bool {
    match op {
        Operand::Constant(c) => match c.const_ {
            mir::Const::Val(ConstValue::Scalar(Scalar::Int(i)), _) => i.is_null(),
            mir::Const::Val(ConstValue::ZeroSized, _) => true,
            _ => false,
        },
        _ => false,
    }
}

fn place_field_target<'tcx>(
    body: &Body<'tcx>,
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    place: &Place<'tcx>,
) -> Option<(DefId, usize, Ty<'tcx>)> {
    if place.projection.is_empty() {
        return None;
    }
    let last_field_pos = place
        .projection
        .iter()
        .rposition(|p| matches!(p, ProjectionElem::Field(..)))?;
    let ProjectionElem::Field(field_idx, raw_field_ty) = place.projection[last_field_pos] else {
        return None;
    };
    let mut cur_ty = body.local_decls[place.local].ty;
    for elem in &place.projection[..last_field_pos] {
        cur_ty = match *elem {
            ProjectionElem::Deref => cur_ty.builtin_deref(true)?,
            ProjectionElem::Field(_, fty) => fty,
            ProjectionElem::Index(_) | ProjectionElem::ConstantIndex { .. } => {
                cur_ty.builtin_index()?
            }
            ProjectionElem::Downcast(_, _) => cur_ty,
            _ => return None,
        };
    }
    let base_ty = instantiate_ty_local(tcx, instance, typing_env, cur_ty).unwrap_or(cur_ty);
    let field_ty =
        instantiate_ty_local(tcx, instance, typing_env, raw_field_ty).unwrap_or(raw_field_ty);
    match base_ty.peel_refs().kind() {
        TyKind::Adt(adt, _) if adt.is_struct() => Some((adt.did(), field_idx.as_usize(), field_ty)),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn record_field_write<'tcx>(
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    local_facts: &LocalIndirectFacts<'tcx>,
    adt_did: DefId,
    fidx: usize,
    fty: Ty<'tcx>,
    op: &Operand<'tcx>,
    span: Span,
    index: &mut CrateIndirectIndex<'tcx>,
) {
    if is_direct_fn_ptr_ty(tcx, fty) {
        if let Some(fns) =
            operand_const_fns(tcx, instance, typing_env, op, &local_facts.fn_targets, span)
        {
            if !fns.is_empty() {
                join_fn_known(&mut index.field_fns, (adt_did, fidx), &fns);
            }
        } else if !is_null_or_none_constant(op) {
            index.field_fns.insert((adt_did, fidx), FnPtrLattice::Unknown);
        }
    }
    if is_dyn_value_ty(tcx, fty) {
        let mut resolved = false;
        if let Operand::Copy(p) | Operand::Move(p) = op {
            if let Some(tys) = local_facts.get_unsize_set(p.local) {
                join_unsize_known_slice(&mut index.field_unsize, (adt_did, fidx), tys);
                resolved = true;
            }
        } else if let Operand::Constant(c) = op {
            let f = extract_const_provenance_facts(tcx, instance, typing_env, c.const_, span);
            if !f.vtable_tys.is_empty() {
                join_unsize_known_slice(&mut index.field_unsize, (adt_did, fidx), &f.vtable_tys);
                resolved = true;
            }
        }
        if !resolved && !is_null_or_none_constant(op) {
            index
                .field_unsize
                .insert((adt_did, fidx), UnsizeLattice::Unknown);
        }
    }
}

fn extract_static_def_id<'tcx>(
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    raw_const: mir::Const<'tcx>,
    span: Span,
) -> Option<DefId> {
    if let mir::Const::Unevaluated(uv, _) = raw_const {
        if matches!(tcx.def_kind(uv.def), DefKind::Static { .. }) {
            return Some(uv.def);
        }
    }
    let instantiated = instance
        .try_instantiate_mir_and_normalize_erasing_regions(
            tcx,
            typing_env,
            EarlyBinder::bind(tcx, raw_const),
        )
        .ok()?;
    let val = match instantiated {
        mir::Const::Val(v, _) => v,
        mir::Const::Unevaluated(uv, _) => {
            if matches!(tcx.def_kind(uv.def), DefKind::Static { .. }) {
                return Some(uv.def);
            }
            if uv.args.has_param() || uv.args.has_escaping_bound_vars() {
                return None;
            }
            tcx.const_eval_resolve(typing_env, uv, span).ok()?
        }
        mir::Const::Ty(_, _) => return None,
    };
    if let ConstValue::Scalar(Scalar::Ptr(ptr, _)) = val {
        if let Some(GlobalAlloc::Static(sdid)) = tcx.try_get_global_alloc(ptr.provenance.alloc_id())
        {
            return Some(sdid);
        }
    }
    None
}

fn operand_static_def_id<'tcx>(
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    op: &Operand<'tcx>,
    static_refs: &FxHashMap<mir::Local, DefId>,
    span: Span,
) -> Option<DefId> {
    match op {
        Operand::Copy(p) | Operand::Move(p) => static_refs.get(&p.local).copied(),
        Operand::Constant(c) => extract_static_def_id(tcx, instance, typing_env, c.const_, span),
        _ => None,
    }
}

fn extract_return_fn_targets<'tcx>(
    tcx: TyCtxt<'tcx>,
    inst: Instance<'tcx>,
    empty_index: &CrateIndirectIndex<'tcx>,
) -> Option<Vec<Instance<'tcx>>> {
    let def_id = inst.def_id();
    if !tcx.is_mir_available(def_id) {
        return None;
    }
    let body = tcx.optimized_mir(def_id);
    let env = if !inst.args.has_param() {
        TypingEnv::fully_monomorphized()
    } else {
        TypingEnv::non_body_analysis(tcx, def_id)
    };
    let facts = LocalIndirectFacts::compute(body, tcx, inst, env, &[], empty_index);
    match facts.fn_targets.get(&mir::RETURN_PLACE) {
        Some(FnPtrLattice::Known(fns)) if !fns.is_empty() => Some(fns.clone()),
        _ => None,
    }
}
