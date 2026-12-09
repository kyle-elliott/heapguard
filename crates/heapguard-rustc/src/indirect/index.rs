//! The crate-wide index of the function pointers and `dyn` values that closed statics and
//! struct fields hold, and the memos of the walk: the functions that calls return and the
//! types that may hold a function pointer.

use super::{
    FnPtrLattice, LocalIndirectFacts, ParamSpec, SpecContext, UnsizeLattice,
    classify_static_cell_path, extract_const_provenance_facts, is_direct_fn_ptr_ty,
    is_dyn_value_ty, is_null_or_none_constant, join_fn_known, join_unsize_known,
    join_unsize_known_slice, operand_const_fns, operand_static_def_id, place_field_target,
    resolve_fn_def_instance, spec,
};
use crate::rustc_util::{
    call_func_def_path, instantiate_ty, is_analyzable_body_owner, is_stdlib_crate,
};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{CrateNum, DefId, DefIndex, LOCAL_CRATE};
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

/// Mutable flow tables populated for `LOCAL_CRATE` at startup and extended lazily for upstream
/// crates whose closed statics or struct fields are queried during `--mode deep`.
#[derive(Debug, Default)]
pub(super) struct IndexTables<'tcx> {
    pub(super) static_fns: FxHashMap<DefId, FnPtrLattice<'tcx>>,
    pub(super) field_fns: FxHashMap<(DefId, usize), FnPtrLattice<'tcx>>,
    pub(super) field_unsize: FxHashMap<(DefId, usize), UnsizeLattice<'tcx>>,
    pub(super) indexed_crates: FxHashSet<CrateNum>,
}

/// Whole-crate sound flow index for:
/// 1. Crate-local or upstream non-exported `static AtomicPtr` / `OnceLock` / `OnceCell` storing
///    `fn(...)` (e.g., runtime SIMD dispatch tables like `memchr` / crypto dispatch).
/// 2. Crate-local or upstream non-exported struct fields storing `fn(...)` / `Option<fn(...)>`
///    (hand-rolled vtables like `bytes::Vtable`, initialized in functions, `static`s, or `const`s).
/// 3. Crate-local or upstream non-exported struct fields storing `&dyn Trait` / `Box<dyn Trait>`.
///
/// Any unknown write, publicly writable field, or incomplete upstream crate MIR poisons/skips the
/// entry so resolution stays sound.
#[derive(Debug)]
pub(crate) struct CrateIndirectIndex<'tcx> {
    tables: RefCell<IndexTables<'tcx>>,
    /// False for the empty scratch index used while scanning bodies so scanning never recurses.
    allow_external: bool,
    /// The number of functions that one value may point to.
    max_fn_targets: usize,
    /// The functions that each instance returns under each specialization of its parameters.
    returns: RefCell<FxHashMap<(Instance<'tcx>, SpecContext<'tcx>), FnPtrLattice<'tcx>>>,
    /// Whether a value of each type may hold a function pointer.
    fn_holding: RefCell<FxHashMap<(TypingEnv<'tcx>, Ty<'tcx>), bool>>,
}

/// The state of [`CrateIndirectIndex::build`] or an on-demand upstream crate scan.
pub(super) struct IndexBuilder<'a, 'tcx> {
    pub(super) tcx: TyCtxt<'tcx>,
    /// The crate currently being scanned (`LOCAL_CRATE` or an upstream dependency).
    pub(super) target_crate: CrateNum,
    /// The crate is a local binary, so none of its items is exported.
    pub(super) is_bin: bool,
    /// Export visibility table for `LOCAL_CRATE` (`None` when scanning an external crate).
    pub(super) vis: Option<&'a EffectiveVisibilities>,
    /// The index without facts, for the bodies that the scan reads on its own.
    pub(super) empty: CrateIndirectIndex<'tcx>,
    pub(super) tables: IndexTables<'tcx>,
    pub(super) max_fn_targets: usize,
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
    fn new(max_fn_targets: usize, allow_external: bool) -> Self {
        Self {
            tables: RefCell::default(),
            allow_external,
            max_fn_targets,
            returns: RefCell::default(),
            fn_holding: RefCell::default(),
        }
    }

    /// Scan all local statics, consts, and MIR bodies once per crate to build sound closed sets,
    /// where one value may point to `max_fn_targets` functions.
    pub(crate) fn build(tcx: TyCtxt<'tcx>, max_fn_targets: usize) -> Self {
        let mut builder = IndexBuilder {
            tcx,
            target_crate: LOCAL_CRATE,
            is_bin: tcx.entry_fn(()).is_some(),
            vis: Some(tcx.effective_visibilities(())),
            empty: Self::new(max_fn_targets, false),
            tables: IndexTables::default(),
            max_fn_targets,
        };
        builder.tables.indexed_crates.insert(LOCAL_CRATE);
        builder.seed_local_statics();
        for local_def_id in tcx.hir_body_owners() {
            builder.scan_item(local_def_id.to_def_id());
        }
        Self {
            tables: RefCell::new(builder.tables),
            allow_external: true,
            max_fn_targets,
            returns: RefCell::default(),
            fn_holding: RefCell::default(),
        }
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
    pub(crate) fn get_static_fns(
        &self,
        tcx: TyCtxt<'tcx>,
        static_did: DefId,
    ) -> Option<Vec<Instance<'tcx>>> {
        if !static_did.is_local()
            && self.allow_external
            && is_closed_external_static(tcx, static_did)
        {
            self.ensure_external_crate_indexed(tcx, static_did.krate);
        }
        self.tables
            .borrow()
            .static_fns
            .get(&static_did)
            .and_then(FnPtrLattice::known)
            .map(<[_]>::to_vec)
    }

    /// The functions that a closed struct field holds.
    pub(crate) fn get_field_fns(
        &self,
        tcx: TyCtxt<'tcx>,
        adt_did: DefId,
        field_idx: usize,
    ) -> Option<Vec<Instance<'tcx>>> {
        if !adt_did.is_local()
            && self.allow_external
            && is_closed_external_adt_field(tcx, adt_did, field_idx)
        {
            self.ensure_external_crate_indexed(tcx, adt_did.krate);
        }
        self.tables
            .borrow()
            .field_fns
            .get(&(adt_did, field_idx))
            .and_then(FnPtrLattice::known)
            .map(<[_]>::to_vec)
    }

    /// The concrete types behind the `dyn` value of a closed struct field.
    pub(crate) fn get_field_unsize(
        &self,
        tcx: TyCtxt<'tcx>,
        adt_did: DefId,
        field_idx: usize,
    ) -> Option<Vec<Ty<'tcx>>> {
        if !adt_did.is_local()
            && self.allow_external
            && is_closed_external_adt_field(tcx, adt_did, field_idx)
        {
            self.ensure_external_crate_indexed(tcx, adt_did.krate);
        }
        self.tables
            .borrow()
            .field_unsize
            .get(&(adt_did, field_idx))
            .and_then(UnsizeLattice::known)
            .map(<[_]>::to_vec)
    }

    /// Lazily indexes all closed statics, consts, and bodies of an upstream crate `cnum` when all
    /// of its analyzable items have MIR available (as in `--mode deep` with `-Zalways-encode-mir`).
    fn ensure_external_crate_indexed(&self, tcx: TyCtxt<'tcx>, cnum: CrateNum) {
        if self.tables.borrow().indexed_crates.contains(&cnum) {
            return;
        }
        self.tables.borrow_mut().indexed_crates.insert(cnum);
        let root_did = cnum.as_def_id();
        if is_stdlib_crate(tcx, root_did) || tcx.crate_name(cnum).as_str() == "proc_macro" {
            return;
        }

        let mut builder = IndexBuilder {
            tcx,
            target_crate: cnum,
            is_bin: false,
            vis: None,
            empty: Self::new(self.max_fn_targets, false),
            tables: IndexTables::default(),
            max_fn_targets: self.max_fn_targets,
        };

        let def_count = tcx.num_extern_def_ids(cnum);
        let mut body_items = Vec::new();
        for idx in 0..def_count {
            let def_id = DefId {
                krate: cnum,
                index: DefIndex::from_usize(idx),
            };
            let kind = tcx.def_kind(def_id);
            match kind {
                DefKind::Fn | DefKind::AssocFn | DefKind::Closure => {
                    if tcx.is_foreign_item(def_id)
                        || (matches!(kind, DefKind::AssocFn)
                            && is_bodyless_trait_assoc(tcx, def_id))
                    {
                        continue;
                    }
                    // Soundness guard: if any body in the upstream crate lacks encoded MIR (e.g.
                    // `--mode fast`), we cannot know all writes to its private statics/fields.
                    if !tcx.is_mir_available(def_id) {
                        return;
                    }
                    body_items.push(def_id);
                }
                DefKind::Static { nested: false, .. } => {
                    if tcx.is_foreign_item(def_id) {
                        continue;
                    }
                    builder.seed_static(def_id);
                    if tcx.is_mir_available(def_id) {
                        body_items.push(def_id);
                    }
                }
                DefKind::Const | DefKind::AssocConst => {
                    if matches!(kind, DefKind::AssocConst) && is_bodyless_trait_assoc(tcx, def_id) {
                        continue;
                    }
                    let const_ty = tcx
                        .type_of(def_id)
                        .instantiate_identity()
                        .skip_normalization();
                    if !builder.adt_has_closed_fn_field(const_ty) {
                        continue;
                    }
                    if has_type_or_const_params(tcx, def_id) {
                        if tcx.trivial_const(def_id).is_none() {
                            body_items.push(def_id);
                        }
                    } else {
                        builder.seed_const(def_id, const_ty);
                    }
                }
                _ => {}
            }
        }

        for def_id in body_items {
            builder.scan_item(def_id);
        }

        let mut dst = self.tables.borrow_mut();
        dst.static_fns.extend(builder.tables.static_fns);
        dst.field_fns.extend(builder.tables.field_fns);
        dst.field_unsize.extend(builder.tables.field_unsize);
    }
}

fn has_type_or_const_params(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    let gens = tcx.generics_of(def_id);
    gens.own_counts().types > 0
        || gens.own_counts().consts > 0
        || gens
            .parent
            .is_some_and(|parent| has_type_or_const_params(tcx, parent))
}

fn is_bodyless_trait_assoc(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    tcx.associated_item(def_id).container == ty::AssocContainer::Trait
        && !tcx.defaultness(def_id).has_value()
}

/// Returns true if an external `static` is non-public (`pub(crate)` or private), so no crate
/// outside its defining crate can write to it.
fn is_closed_external_static(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    !def_id.is_local() && !tcx.visibility(def_id).is_public()
}

/// Returns true if an external struct field belongs to a non-public struct or is itself non-public,
/// so no crate outside its defining crate can construct or assign that field.
fn is_closed_external_adt_field(tcx: TyCtxt<'_>, adt_did: DefId, field_idx: usize) -> bool {
    if adt_did.is_local() {
        return false;
    }
    if !tcx.visibility(adt_did).is_public() {
        return true;
    }
    let adt_def = tcx.adt_def(adt_did);
    adt_def.is_struct()
        && adt_def
            .non_enum_variant()
            .fields
            .iter()
            .nth(field_idx)
            .is_some_and(|f| !tcx.visibility(f.did).is_public())
}

impl<'tcx> IndexBuilder<'_, 'tcx> {
    /// No crate outside `self.target_crate` can write the static.
    pub(super) fn is_closed_static(&self, def_id: DefId) -> bool {
        if def_id.krate != self.target_crate {
            return false;
        }
        if let Some(local_id) = def_id.as_local() {
            self.is_bin || self.vis.is_some_and(|v| !v.is_exported(local_id))
        } else {
            is_closed_external_static(self.tcx, def_id)
        }
    }

    /// No crate outside `self.target_crate` can write the field.
    pub(super) fn is_closed_adt_field(&self, adt_did: DefId, field_idx: usize) -> bool {
        if adt_did.krate != self.target_crate {
            return false;
        }
        if let Some(local_adt) = adt_did.as_local() {
            if self.is_bin || self.vis.is_some_and(|v| !v.is_exported(local_adt)) {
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
                    .is_some_and(|f_local| self.vis.is_some_and(|v| !v.is_exported(f_local)))
        } else {
            is_closed_external_adt_field(self.tcx, adt_did, field_idx)
        }
    }

    /// Normalizes fn instances stored in whole-crate tables so polymorphic non-closure items
    /// carry their own identity `GenericArgs` (pairing cleanly with
    /// `TypingEnv::non_body_analysis(tcx, def_id)`).
    pub(super) fn join_table_fns<K: Eq + std::hash::Hash>(
        tcx: TyCtxt<'tcx>,
        map: &mut FxHashMap<K, FnPtrLattice<'tcx>>,
        key: K,
        fns: &[Instance<'tcx>],
        max_fn_targets: usize,
    ) {
        let mut normalized = Vec::with_capacity(fns.len());
        for &inst in fns {
            if inst.args.has_param()
                || inst.args.has_infer()
                || inst.args.has_placeholders()
                || inst.args.has_escaping_bound_vars()
            {
                // `GenericArgs::identity_for_item` on a closure replaces its signature slot with
                // a raw `TyKind::Param`, so never normalize closure instances that way.
                if let ty::InstanceKind::Item(def_id) = inst.def
                    && !tcx.is_closure_like(def_id)
                {
                    normalized.push(Instance::new_raw(
                        def_id,
                        GenericArgs::identity_for_item(tcx, def_id),
                    ));
                } else {
                    map.insert(key, FnPtrLattice::Unknown);
                    return;
                }
            } else {
                normalized.push(inst);
            }
        }
        join_fn_known(map, key, &normalized, max_fn_targets);
    }

    /// Records the writes of one function, closure, `static`, or `const` into closed statics and
    /// struct fields (including hand-rolled vtables like `bytes::Vtable`).
    fn scan_item(&mut self, def_id: DefId) {
        let tcx = self.tcx;
        let kind = tcx.def_kind(def_id);
        let (body, is_const_like) = if is_analyzable_body_owner(tcx, def_id) {
            // `#[derive(Clone)]` only copies existing fields from `&self` into a new `Self`
            // without introducing any new `fn_ptr` or `dyn` concrete types; scanning it with
            // an empty index would spuriously self-poison `#[derive(Clone)]` structs!
            if def_id.is_local()
                && crate::span::is_from_derive_macro(tcx.def_span(def_id))
                && tcx.def_path_str(def_id).ends_with("::clone")
            {
                return;
            }
            (tcx.optimized_mir(def_id), false)
        } else if matches!(
            kind,
            DefKind::Static { nested: false, .. } | DefKind::Const | DefKind::AssocConst
        ) && (!matches!(kind, DefKind::AssocConst)
            || !is_bodyless_trait_assoc(tcx, def_id))
            && !tcx.is_foreign_item(def_id)
            && (def_id.is_local()
                || (matches!(kind, DefKind::Const | DefKind::AssocConst)
                    && has_type_or_const_params(tcx, def_id)
                    && tcx.trivial_const(def_id).is_none())
                || tcx.is_mir_available(def_id))
        {
            // A `static mut` or a `static` with interior mutability (`!Freeze`, e.g. containing
            // `AtomicUsize` / `UnsafeCell`) has writable memory: never trust its initializer as
            // immutable struct-field provenance, and poison the struct's closed fields instead.
            if let DefKind::Static { mutability, .. } = kind {
                let env = TypingEnv::non_body_analysis(tcx, def_id);
                let static_ty = tcx
                    .type_of(def_id)
                    .instantiate_identity()
                    .skip_normalization();
                if mutability.is_mut() || !static_ty.is_freeze(tcx, env) {
                    self.poison_struct_fields(static_ty);
                    return;
                }
            }
            (tcx.mir_for_ctfe(def_id), true)
        } else {
            return;
        };

        let instance = Instance::new_raw(def_id, GenericArgs::identity_for_item(tcx, def_id));
        let typing_env = TypingEnv::non_body_analysis(tcx, def_id);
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
            if !is_const_like {
                self.scan_static_write(&scanned, bb_data);
            }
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
                let fty =
                    instantiate_ty(tcx, scanned.instance, scanned.typing_env, fty).unwrap_or(fty);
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
            instantiate_ty(tcx, scanned.instance, scanned.typing_env, raw_ty).unwrap_or(raw_ty)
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
                    Self::join_table_fns(
                        tcx,
                        &mut self.tables.field_fns,
                        field,
                        &[inst],
                        self.max_fn_targets,
                    );
                } else {
                    self.tables.field_fns.insert(field, FnPtrLattice::Unknown);
                }
            }
            Rvalue::Cast(
                mir::CastKind::PointerCoercion(ty::adjustment::PointerCoercion::Unsize, _),
                op,
                _,
            ) => {
                let src_ty = source_ty(op);
                if matches!(src_ty.peel_refs().kind(), TyKind::Dynamic(..)) {
                    self.tables
                        .field_unsize
                        .insert(field, UnsizeLattice::Unknown);
                } else {
                    join_unsize_known(&mut self.tables.field_unsize, field, src_ty);
                }
            }
            _ => {
                if is_direct_fn_ptr_ty(tcx, fty) {
                    self.tables.field_fns.insert(field, FnPtrLattice::Unknown);
                }
                if is_dyn_value_ty(tcx, fty) {
                    self.tables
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
                Self::join_table_fns(
                    tcx,
                    &mut self.tables.field_fns,
                    field,
                    &fns,
                    self.max_fn_targets,
                );
            } else if !is_null_or_none_constant(op) {
                self.tables.field_fns.insert(field, FnPtrLattice::Unknown);
            }
        }
        if is_dyn_value_ty(tcx, fty) {
            let mut resolved = false;
            match op {
                Operand::Copy(p) | Operand::Move(p) => {
                    if let Some(tys) = scanned.facts.get_unsize_set(p.local) {
                        join_unsize_known_slice(&mut self.tables.field_unsize, field, tys);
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
                        self.max_fn_targets,
                    );
                    if f.complete && !f.vtable_tys.is_empty() {
                        join_unsize_known_slice(
                            &mut self.tables.field_unsize,
                            field,
                            &f.vtable_tys,
                        );
                        resolved = true;
                    }
                }
                Operand::RuntimeChecks(_) => {}
            }
            if !resolved && !is_null_or_none_constant(op) {
                self.tables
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
        let (is_atomic_ptr, is_once_cell) = classify_static_cell_path(&callee_path);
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
                    Self::join_table_fns(
                        tcx,
                        &mut self.tables.static_fns,
                        static_did,
                        &fns,
                        self.max_fn_targets,
                    );
                } else if !is_null_or_none_constant(&val_arg.node) {
                    self.tables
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
            let init_ty = instantiate_ty(tcx, scanned.instance, scanned.typing_env, init_ty)
                .unwrap_or(init_ty);
            let ret_fns = resolve_fn_def_instance(tcx, scanned.typing_env, init_ty)
                .and_then(|init_inst| self.return_fn_targets(init_inst));
            if let Some(ret_fns) = ret_fns {
                Self::join_table_fns(
                    tcx,
                    &mut self.tables.static_fns,
                    static_did,
                    &ret_fns,
                    self.max_fn_targets,
                );
            } else {
                self.tables
                    .static_fns
                    .insert(static_did, FnPtrLattice::Unknown);
            }
        }
    }
}
