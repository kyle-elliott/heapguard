//! Seeding of whole-crate indirect-call tables from evaluated `static` and `const`
//! initializers, including non-generic upstream statics/consts (whose `.rmeta` omits
//! `mir_for_ctfe`) and `LazyLock` / `LazyCell` initializer functions.

use super::index::IndexBuilder;
use super::{
    FnPtrLattice, LocalIndirectFacts, UnsizeLattice, is_direct_fn_ptr_ty, is_dyn_value_ty,
    resolve_fn_def_instance, walk_const_allocation,
};
use crate::rustc_util::{is_lazy_cell_adt, resolve_env};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::DefId;
use rustc_middle::mir;
use rustc_middle::mir::interpret::{ConstAllocation, GlobalAlloc, GlobalId};
use rustc_middle::ty::{self, GenericArgs, Instance, Ty, TyKind, TypeVisitableExt, TypingEnv};

impl<'tcx> IndexBuilder<'_, 'tcx> {
    /// Seeds the local closed statics from their initializers.
    pub(super) fn seed_local_statics(&mut self) {
        for local_def_id in self.tcx.hir_body_owners() {
            let def_id = local_def_id.to_def_id();
            if matches!(
                self.tcx.def_kind(def_id),
                DefKind::Static { nested: false, .. }
            ) {
                self.seed_static(def_id);
            }
        }
    }

    /// Seeds one closed static from its evaluated initializer (e.g.,
    /// `static FN: AtomicPtr<()> = AtomicPtr::new(detect as *mut ());` or
    /// `static SHARED_VTABLE: Vtable = Vtable { ... };`).
    pub(super) fn seed_static(&mut self, def_id: DefId) {
        let tcx = self.tcx;
        let DefKind::Static {
            mutability,
            nested: false,
            ..
        } = tcx.def_kind(def_id)
        else {
            return;
        };
        let static_ty = tcx
            .type_of(def_id)
            .instantiate_identity()
            .skip_normalization();
        let env = TypingEnv::non_body_analysis(tcx, def_id);
        let frozen = !mutability.is_mut() && static_ty.is_freeze(tcx, env);

        if !frozen {
            self.poison_struct_fields(static_ty);
        }

        let Ok(alloc) = tcx.eval_static_initializer(def_id) else {
            return;
        };

        if frozen {
            self.seed_adt_fields_from_alloc(static_ty, alloc);
        }

        if !self.is_closed_static(def_id) {
            return;
        }
        if let Some(lazy_init) = self.lazy_lock_init_fns(def_id, static_ty, alloc) {
            match lazy_init {
                FnPtrLattice::Known(fns) if !fns.is_empty() => Self::join_table_fns(
                    tcx,
                    &mut self.tables.static_fns,
                    def_id,
                    &fns,
                    self.max_fn_targets,
                ),
                FnPtrLattice::Unknown => {
                    self.tables.static_fns.insert(def_id, FnPtrLattice::Unknown);
                }
                FnPtrLattice::Known(_) => {}
            }
            return;
        }
        let facts = walk_const_allocation(tcx, alloc, self.max_fn_targets);
        match facts.known_fns() {
            Some(fns) => Self::join_table_fns(
                tcx,
                &mut self.tables.static_fns,
                def_id,
                fns,
                self.max_fn_targets,
            ),
            None if !facts.complete => {
                self.tables.static_fns.insert(def_id, FnPtrLattice::Unknown);
            }
            None => {}
        }
    }

    /// Seeds closed struct fn-pointer fields from a non-generic evaluated `const` item.
    pub(super) fn seed_const(&mut self, def_id: DefId, const_ty: Ty<'tcx>) {
        let tcx = self.tcx;
        let args = GenericArgs::for_item(tcx, def_id, |_, _| tcx.lifetimes.re_erased.into());
        let env = TypingEnv::fully_monomorphized();
        let Ok(alloc) = tcx.eval_to_allocation_raw(env.as_query_input(GlobalId {
            instance: Instance::new_raw(def_id, args),
            promoted: None,
        })) else {
            return;
        };
        if let GlobalAlloc::Memory(mem) = tcx.global_alloc(alloc.alloc_id) {
            self.seed_adt_fields_from_alloc(const_ty, mem);
        }
    }

    /// Whether `ty` is a struct of `self.target_crate` with at least one closed direct fn-ptr
    /// field.
    pub(super) fn adt_has_closed_fn_field(&self, ty: Ty<'tcx>) -> bool {
        let tcx = self.tcx;
        let TyKind::Adt(adt, args) = ty.kind() else {
            return false;
        };
        if !adt.is_struct() || adt.did().krate != self.target_crate {
            return false;
        }
        adt.non_enum_variant()
            .fields
            .iter()
            .enumerate()
            .any(|(i, f)| {
                self.is_closed_adt_field(adt.did(), i)
                    && is_direct_fn_ptr_ty(tcx, f.ty(tcx, *args).skip_normalization())
            })
    }

    /// Extracts fn-pointer provenance at each closed field offset of a frozen struct allocation.
    fn seed_adt_fields_from_alloc(&mut self, ty: Ty<'tcx>, alloc: ConstAllocation<'tcx>) {
        if ty.has_param() || !self.adt_has_closed_fn_field(ty) {
            return;
        }
        let tcx = self.tcx;
        let TyKind::Adt(adt, args) = ty.kind() else {
            return;
        };
        let env = TypingEnv::fully_monomorphized();
        let Ok(layout) = tcx.layout_of(env.as_query_input(ty)) else {
            return;
        };
        let ptr_size = tcx.data_layout.pointer_size();
        let inner = alloc.inner();
        for (fidx, field) in adt.non_enum_variant().fields.iter().enumerate() {
            if !self.is_closed_adt_field(adt.did(), fidx) {
                continue;
            }
            let fty = field.ty(tcx, *args).skip_normalization();
            if !is_direct_fn_ptr_ty(tcx, fty) {
                continue;
            }
            let start = layout.fields.offset(fidx);
            let end = start + ptr_size;
            let mut found = Vec::new();
            for &(_, prov) in inner.provenance().ptrs().range(start..end) {
                if let GlobalAlloc::Function { instance } = tcx.global_alloc(prov.alloc_id()) {
                    found.push(instance);
                }
            }
            if !found.is_empty() {
                Self::join_table_fns(
                    tcx,
                    &mut self.tables.field_fns,
                    (adt.did(), fidx),
                    &found,
                    self.max_fn_targets,
                );
            }
        }
    }

    /// Poisons closed fn-pointer and `dyn` fields of a struct held in mutable/interior-mutable
    /// static memory.
    pub(super) fn poison_struct_fields(&mut self, ty: Ty<'tcx>) {
        let tcx = self.tcx;
        let TyKind::Adt(adt, _) = ty.kind() else {
            return;
        };
        if !adt.is_struct() {
            return;
        }
        for (fidx, field) in adt.non_enum_variant().fields.iter().enumerate() {
            if !self.is_closed_adt_field(adt.did(), fidx) {
                continue;
            }
            let fty = tcx
                .type_of(field.did)
                .instantiate_identity()
                .skip_normalization();
            if is_direct_fn_ptr_ty(tcx, fty) {
                self.tables
                    .field_fns
                    .insert((adt.did(), fidx), FnPtrLattice::Unknown);
            }
            if is_dyn_value_ty(tcx, fty) {
                self.tables
                    .field_unsize
                    .insert((adt.did(), fidx), UnsizeLattice::Unknown);
            }
        }
    }

    /// For a closed `static LazyLock<T, F>` / `LazyCell<T, F>`, resolves the function pointers
    /// returned by its initializer `F` (rather than `F` itself).
    fn lazy_lock_init_fns(
        &self,
        def_id: DefId,
        static_ty: Ty<'tcx>,
        alloc: ConstAllocation<'tcx>,
    ) -> Option<FnPtrLattice<'tcx>> {
        let tcx = self.tcx;
        let TyKind::Adt(adt, args) = static_ty.kind() else {
            return None;
        };
        if !is_lazy_cell_adt(tcx, adt.did()) {
            return None;
        }
        let val_ty = args.types().next()?;
        let init_ty = args.types().nth(1)?;
        let env = TypingEnv::non_body_analysis(tcx, def_id);
        if !self.empty.may_hold_fn_ptr(tcx, env, val_ty) {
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
        let facts = walk_const_allocation(tcx, alloc, self.max_fn_targets);
        let Some(init_fns) = facts.known_fns() else {
            return Some(FnPtrLattice::Unknown);
        };
        let mut combined = FnPtrLattice::Known(Vec::new());
        for &init_inst in init_fns {
            match self.return_fn_targets(init_inst) {
                Some(ret_fns) => combined.join_known(&ret_fns, self.max_fn_targets),
                None => return Some(FnPtrLattice::Unknown),
            }
        }
        Some(combined)
    }

    /// The functions that `inst` returns, when they are known.
    pub(super) fn return_fn_targets(&self, inst: Instance<'tcx>) -> Option<Vec<Instance<'tcx>>> {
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
        let (env, _) = resolve_env(
            resolved_inst.args,
            TypingEnv::non_body_analysis(tcx, def_id),
        );
        let facts = LocalIndirectFacts::compute(body, tcx, resolved_inst, env, &[], &self.empty);
        facts
            .fn_targets
            .get(&mir::RETURN_PLACE)
            .and_then(FnPtrLattice::known)
            .map(<[_]>::to_vec)
    }
}
