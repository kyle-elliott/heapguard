//! Seeding of whole-crate indirect-call tables from evaluated `static` and `const`
//! initializers, including non-generic upstream statics/consts (whose `.rmeta` omits
//! `mir_for_ctfe`) and `LazyLock` / `LazyCell` initializer functions.

use super::index::IndexBuilder;
use super::{
    FnPtrLattice, LocalIndirectFacts, UnsizeLattice, is_direct_fn_ptr_ty, is_dyn_value_ty,
    resolve_fn_def_instance, walk_const_allocation,
};
use crate::rustc_util::{
    is_concrete_monomorphic, is_lazy_cell_adt, resolve_env, unwrap_closure_shim,
};
use rustc_hash::FxHashSet;
use rustc_hir::Mutability;
use rustc_hir::def::DefKind;
use rustc_hir::def_id::DefId;
use rustc_middle::mir;
use rustc_middle::mir::interpret::{ConstAllocation, GlobalAlloc, GlobalId};
use rustc_middle::ty::{self, GenericArgs, Instance, Ty, TyKind, TypingEnv};

impl<'tcx> IndexBuilder<'tcx> {
    /// Returns the unnormalized type and non-body `TypingEnv` of a `static` item.
    pub(super) fn static_type_and_env(&self, def_id: DefId) -> (Ty<'tcx>, TypingEnv<'tcx>) {
        let tcx = self.tcx;
        let static_ty = tcx
            .type_of(def_id)
            .instantiate_identity()
            .skip_normalization();
        (static_ty, TypingEnv::non_body_analysis(tcx, def_id))
    }

    /// Returns true if a `static` has immutable, non-thread-local, `Freeze` storage.
    pub(super) fn is_frozen_static(
        &self,
        def_id: DefId,
        mutability: Mutability,
        static_ty: Ty<'tcx>,
    ) -> bool {
        let tcx = self.tcx;
        !mutability.is_mut()
            && !tcx.is_thread_local_static(def_id)
            && static_ty.is_freeze(tcx, TypingEnv::non_body_analysis(tcx, def_id))
    }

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
    ///
    /// Returns whether the static has immutable (`Freeze`, non-`mut`, non-thread-local) storage.
    pub(super) fn seed_static(&mut self, def_id: DefId) -> bool {
        let tcx = self.tcx;
        let DefKind::Static {
            mutability,
            nested: false,
            ..
        } = tcx.def_kind(def_id)
        else {
            return false;
        };
        let (static_ty, env) = self.static_type_and_env(def_id);
        let frozen = !mutability.is_mut()
            && !tcx.is_thread_local_static(def_id)
            && static_ty.is_freeze(tcx, env);

        if !frozen {
            self.poison_struct_fields(static_ty);
        }

        let Ok(alloc) = tcx.eval_static_initializer(def_id) else {
            return frozen;
        };
        self.poison_pointed_statics(alloc);

        if frozen && self.adt_has_closed_fn_field(static_ty) {
            self.seed_adt_fields_from_alloc(static_ty, alloc);
        }

        if !self.is_closed_static(def_id) {
            return frozen;
        }
        if let Some(lazy_init) = self.lazy_lock_init_fns(env, static_ty, alloc) {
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
            return frozen;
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
        frozen
    }

    /// Poisons the writable closed statics that the memory of `alloc` points to, directly or
    /// through the memory it points to: a write through such a pointer is not a use of the static
    /// that the scan of a body sees. The memory of another static is that static's to check.
    fn poison_pointed_statics(&mut self, alloc: ConstAllocation<'tcx>) {
        let tcx = self.tcx;
        let mut nested = Vec::new();
        let mut visited = FxHashSet::default();
        let mut memory = alloc;
        loop {
            for &(_, prov) in memory.inner().provenance().ptrs().iter() {
                let alloc_id = prov.alloc_id();
                match tcx.global_alloc(alloc_id) {
                    GlobalAlloc::Static(static_did) => self.poison_writable_static(static_did),
                    GlobalAlloc::Memory(inner) if visited.insert(alloc_id) => nested.push(inner),
                    _ => {}
                }
            }
            let Some(next) = nested.pop() else {
                return;
            };
            memory = next;
        }
    }

    /// Seeds closed struct fn-pointer fields from a non-generic evaluated `const` item whose type
    /// has already passed [`Self::adt_has_closed_fn_field`].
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
        if !is_concrete_monomorphic(ty) {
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
        env: TypingEnv<'tcx>,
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
        if !self.empty.may_hold_fn_ptr(tcx, env, val_ty) {
            return Some(FnPtrLattice::Known(Vec::new()));
        }

        // Case 1: `LazyLock<T, ClosureOrFnDef>` where `F` is a concrete closure / fn item.
        if let Some(init_inst) = resolve_fn_def_instance(tcx, env, init_ty) {
            return Some(match self.return_fn_targets(init_inst, env) {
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
            match self.return_fn_targets(init_inst, env) {
                Some(ret_fns) => combined.join_known(&ret_fns, self.max_fn_targets),
                None => return Some(FnPtrLattice::Unknown),
            }
        }
        Some(combined)
    }

    /// The functions that `inst` returns, when they are known.
    pub(super) fn return_fn_targets(
        &self,
        inst: Instance<'tcx>,
        caller_env: TypingEnv<'tcx>,
    ) -> Option<Vec<Instance<'tcx>>> {
        let tcx = self.tcx;
        let resolved_inst = unwrap_closure_shim(inst);
        let ty::InstanceKind::Item(def_id) = resolved_inst.def else {
            return None;
        };
        if !tcx.is_mir_available(def_id) || tcx.is_foreign_item(def_id) {
            return None;
        }
        let body = tcx.optimized_mir(def_id);
        let (env, _) = resolve_env(resolved_inst.args, caller_env);
        let mut facts =
            LocalIndirectFacts::compute(body, tcx, resolved_inst, env, &[], &self.empty);
        match facts.fn_targets.remove(&mir::RETURN_PLACE) {
            Some(FnPtrLattice::Known(fns)) if !fns.is_empty() => Some(fns),
            _ => None,
        }
    }
}
