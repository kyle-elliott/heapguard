//! The crate-wide index of the function pointers and `dyn` values that closed statics and
//! struct fields hold, and the memos of the walk: the functions that calls return and the
//! types that may hold a function pointer.

use super::symbolic::SymbolicReturns;
use super::{
    FnPtrLattice, LocalIndirectFacts, OperandStatics, ParamSpec, Refers, SpecContext, StaticCellOp,
    StaticRefs, UnsizeLattice, const_static_def_id, extract_const_provenance_facts,
    is_direct_fn_ptr_ty, is_dyn_value_ty, is_null_or_none_constant, join_fn_known,
    join_unsize_coercion, join_unsize_known_slice, operand_const_fns, operand_statics,
    place_field_target, reified_fns, resolve_fn_def_instance, spec,
};
use crate::rustc_util::{
    call_fn_def_id, instantiate_ty, is_analyzable_body_kind, is_analyzable_body_owner,
    is_concrete_monomorphic, is_private_in_defining_crate, is_sysroot_crate, polymorphic_instance,
};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{CrateNum, DefId, DefIndex, LOCAL_CRATE};
use rustc_middle::mir::visit::{MutatingUseContext, PlaceContext, Visitor};
use rustc_middle::mir::{
    self, AggregateKind, BasicBlockData, Body, ConstOperand, InlineAsmOperand, Local, Location,
    Operand, Place, Rvalue, StatementKind, Terminator, TerminatorKind,
};
use rustc_middle::ty::{self, Instance, Ty, TyCtxt, TypingEnv};
use rustc_span::{ExpnKind, MacroKind, Span, sym};
use std::borrow::Cow;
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
    /// Whether a constant of each type may carry function-pointer or vtable provenance.
    const_provenance: RefCell<FxHashMap<(TypingEnv<'tcx>, Ty<'tcx>), bool>>,
    /// Whether each callee writes no other function behind each of its arguments
    /// ([`spec::keeps_parametric_argument`]).
    kept_args: RefCell<FxHashMap<(TypingEnv<'tcx>, Instance<'tcx>, usize), bool>>,
    /// The calls of conditions whose return values the walk under argument placeholders keeps.
    pub(crate) symbolic_returns: SymbolicReturns,
}

/// The state of [`CrateIndirectIndex::build`] or an on-demand upstream crate scan.
pub(super) struct IndexBuilder<'tcx> {
    pub(super) tcx: TyCtxt<'tcx>,
    /// The crate currently being scanned (`LOCAL_CRATE` or an upstream dependency).
    pub(super) target_crate: CrateNum,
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
            const_provenance: RefCell::default(),
            kept_args: RefCell::default(),
            symbolic_returns: SymbolicReturns::default(),
        }
    }

    /// Scan all local statics, consts, and MIR bodies once per crate to build sound closed sets,
    /// where one value may point to `max_fn_targets` functions.
    pub(crate) fn build(tcx: TyCtxt<'tcx>, max_fn_targets: usize) -> Self {
        let mut builder = IndexBuilder {
            tcx,
            target_crate: LOCAL_CRATE,
            empty: Self::new(max_fn_targets, false),
            tables: IndexTables::default(),
            max_fn_targets,
        };
        builder.tables.indexed_crates.insert(LOCAL_CRATE);
        builder.seed_local_statics();
        for local_def_id in tcx.hir_body_owners() {
            builder.scan_local_item(local_def_id.to_def_id());
        }
        Self {
            tables: RefCell::new(builder.tables),
            allow_external: true,
            max_fn_targets,
            returns: RefCell::default(),
            fn_holding: RefCell::default(),
            const_provenance: RefCell::default(),
            kept_args: RefCell::default(),
            symbolic_returns: SymbolicReturns::default(),
        }
    }

    /// The number of functions that one value may point to.
    pub(crate) fn max_fn_targets(&self) -> usize {
        self.max_fn_targets
    }

    /// Whether the facts of a body keep a reified method of a type parameter as the method
    /// itself ([`ReifiedFns::Method`](super::reify::ReifiedFns::Method)): those of the walk,
    /// whose calls through it resolve under the environment of the body that reifies it. The
    /// scans of the index record values that other bodies read under theirs.
    pub(super) fn keeps_type_parameter_methods(&self) -> bool {
        self.allow_external
    }

    /// Whether a value of `ty` may hold a function pointer.
    pub(crate) fn may_hold_fn_ptr(
        &self,
        tcx: TyCtxt<'tcx>,
        typing_env: TypingEnv<'tcx>,
        ty: Ty<'tcx>,
    ) -> bool {
        *self
            .fn_holding
            .borrow_mut()
            .entry((typing_env, ty))
            .or_insert_with(|| spec::may_hold_fn_ptr(tcx, typing_env, ty))
    }

    /// Whether a constant of `ty` may hold function-pointer or vtable provenance.
    pub(crate) fn may_hold_const_provenance(
        &self,
        tcx: TyCtxt<'tcx>,
        typing_env: TypingEnv<'tcx>,
        ty: Ty<'tcx>,
    ) -> bool {
        *self
            .const_provenance
            .borrow_mut()
            .entry((typing_env, ty))
            .or_insert_with(|| spec::may_hold_const_provenance(tcx, typing_env, ty))
    }

    /// Whether `callee` writes no other function behind its argument `arg`
    /// ([`spec::keeps_parametric_argument`]).
    pub(crate) fn keeps_parametric_argument(
        &self,
        tcx: TyCtxt<'tcx>,
        typing_env: TypingEnv<'tcx>,
        callee: Instance<'tcx>,
        arg: usize,
    ) -> bool {
        let key = (typing_env, callee, arg);
        if let Some(&kept) = self.kept_args.borrow().get(&key) {
            return kept;
        }
        let kept = spec::keeps_parametric_argument(tcx, self, typing_env, callee, arg);
        self.kept_args.borrow_mut().insert(key, kept);
        kept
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
            && is_private_in_defining_crate(tcx, static_did)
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
            && is_closed_adt_field(tcx, adt_did, field_idx)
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

    /// Whether field `field_idx` of the local struct `adt_did` holds only the functions that the
    /// crate writes into it.
    pub(super) fn closes_local_field(&self, adt_did: DefId, field_idx: usize) -> bool {
        adt_did.is_local()
            && self
                .tables
                .borrow()
                .field_fns
                .get(&(adt_did, field_idx))
                .and_then(FnPtrLattice::known)
                .is_some()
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
            && is_closed_adt_field(tcx, adt_did, field_idx)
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
        if is_sysroot_crate(tcx, cnum) {
            return;
        }

        let mut builder = IndexBuilder {
            tcx,
            target_crate: cnum,
            empty: Self::new(self.max_fn_targets, false),
            tables: IndexTables::default(),
            max_fn_targets: self.max_fn_targets,
        };

        let def_count = tcx.num_extern_def_ids(cnum);
        let mut mir_items: Vec<(DefId, bool)> = Vec::new();
        for idx in 0..def_count {
            let def_id = DefId {
                krate: cnum,
                index: DefIndex::from_usize(idx),
            };
            let kind = tcx.def_kind(def_id);
            if is_analyzable_body_kind(kind) {
                if tcx.is_foreign_item(def_id)
                    || (matches!(kind, DefKind::AssocFn) && is_bodyless_trait_assoc(tcx, def_id))
                {
                    continue;
                }
                // Soundness guard: if any body in the upstream crate lacks encoded MIR (e.g.
                // `--mode fast`), we cannot know all writes to its private statics/fields.
                if !tcx.is_mir_available(def_id) {
                    return;
                }
                mir_items.push((def_id, false));
                continue;
            }
            match kind {
                DefKind::Static { nested: false, .. } => {
                    if tcx.is_foreign_item(def_id) {
                        continue;
                    }
                    let frozen = builder.seed_static(def_id);
                    if frozen && tcx.is_mir_available(def_id) {
                        mir_items.push((def_id, true));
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
                            mir_items.push((def_id, true));
                        }
                    } else {
                        builder.seed_const(def_id, const_ty);
                    }
                }
                _ => {}
            }
        }

        for (def_id, is_const_like) in mir_items {
            let body = if is_const_like {
                tcx.mir_for_ctfe(def_id)
            } else {
                tcx.optimized_mir(def_id)
            };
            builder.scan_mir_body(def_id, body, is_const_like);
        }

        let mut dst = self.tables.borrow_mut();
        dst.static_fns.extend(builder.tables.static_fns);
        dst.field_fns.extend(builder.tables.field_fns);
        dst.field_unsize.extend(builder.tables.field_unsize);
    }
}

/// Whether `def_id` is the `clone` of a `#[derive(Clone)]`, which copies each field of `self`.
fn is_derived_clone(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    tcx.opt_item_name(def_id) == Some(sym::clone) && {
        let span = tcx.def_span(def_id);
        span.from_expansion()
            && span.ctxt().outer_expn_data().kind == ExpnKind::Macro(MacroKind::Derive, sym::Clone)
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

/// Returns true if a struct field belongs to a struct private to its defining crate or is itself
/// private to its defining crate, so no outside crate can construct or assign that field.
fn is_closed_adt_field(tcx: TyCtxt<'_>, adt_did: DefId, field_idx: usize) -> bool {
    let adt_def = tcx.adt_def(adt_did);
    if !adt_def.is_struct() {
        return false;
    }
    let Some(field) = adt_def.non_enum_variant().fields.iter().nth(field_idx) else {
        return false;
    };
    is_private_in_defining_crate(tcx, adt_did) || is_private_in_defining_crate(tcx, field.did)
}

impl<'tcx> IndexBuilder<'tcx> {
    /// No crate outside `self.target_crate` can write the static.
    pub(super) fn is_closed_static(&self, def_id: DefId) -> bool {
        def_id.krate == self.target_crate && is_private_in_defining_crate(self.tcx, def_id)
    }

    /// No crate outside `self.target_crate` can write the field.
    pub(super) fn is_closed_adt_field(&self, adt_did: DefId, field_idx: usize) -> bool {
        adt_did.krate == self.target_crate && is_closed_adt_field(self.tcx, adt_did, field_idx)
    }

    /// The declared type of the field `field_idx` of the struct `adt_did` when no crate outside
    /// `self.target_crate` can write it. The index tracks a field by its declared type: a field of
    /// a type parameter (`f: P`), which a generic body writes with values that the scan does not
    /// see, has no entry, whatever type an instance gives it.
    pub(super) fn closed_field_ty(&self, adt_did: DefId, field_idx: usize) -> Option<Ty<'tcx>> {
        if !self.is_closed_adt_field(adt_did, field_idx) {
            return None;
        }
        let field = self
            .tcx
            .adt_def(adt_did)
            .non_enum_variant()
            .fields
            .iter()
            .nth(field_idx)?;
        Some(
            self.tcx
                .type_of(field.did)
                .instantiate_identity()
                .skip_normalization(),
        )
    }

    /// Makes unknown the closed fields that a mutable borrow of `borrowed` reaches: the code that
    /// gets `&mut self.cb` (`mem::replace`) may write any value there. A borrow of the memory that
    /// a field points to (`&mut *self.handler`) leaves the field as it is.
    fn poison_borrowed_fields(&mut self, body: &Body<'tcx>, borrowed: &Place<'tcx>) {
        let tcx = self.tcx;
        let last_deref = borrowed
            .projection
            .iter()
            .rposition(|elem| matches!(elem, mir::ProjectionElem::Deref));
        for (pos, (base, elem)) in borrowed.iter_projections().enumerate() {
            let mir::ProjectionElem::Field(field_idx, _) = elem else {
                continue;
            };
            if last_deref.is_some_and(|deref| pos < deref) {
                continue;
            }
            let ty::TyKind::Adt(adt, _) = base.ty(body, tcx).ty.kind() else {
                continue;
            };
            if !adt.is_struct() {
                continue;
            }
            let field = (adt.did(), field_idx.as_usize());
            let Some(declared) = self.closed_field_ty(field.0, field.1) else {
                continue;
            };
            if is_direct_fn_ptr_ty(tcx, declared) {
                self.tables.field_fns.insert(field, FnPtrLattice::Unknown);
            }
            if is_dyn_value_ty(tcx, declared) {
                self.tables
                    .field_unsize
                    .insert(field, UnsizeLattice::Unknown);
            }
        }
    }

    /// Nothing is known of the functions of the closed static `def_id` when the program can write
    /// it (`static mut`, thread-local, or interior mutability): for a use of it whose writes the
    /// scan does not record.
    pub(super) fn poison_writable_static(&mut self, def_id: DefId) {
        let DefKind::Static {
            mutability,
            nested: false,
            ..
        } = self.tcx.def_kind(def_id)
        else {
            return;
        };
        if !self.is_closed_static(def_id) {
            return;
        }
        let (static_ty, _) = self.static_type_and_env(def_id);
        if !self.is_frozen_static(def_id, mutability, static_ty) {
            self.tables.static_fns.insert(def_id, FnPtrLattice::Unknown);
        }
    }

    /// Normalizes fn instances stored in whole-crate tables so a polymorphic item other than a
    /// closure is its [`polymorphic_instance`], which a call through the table resolves in the
    /// environment of its declaration; a polymorphic closure makes the entry unknown.
    pub(super) fn join_table_fns<K: Eq + std::hash::Hash>(
        tcx: TyCtxt<'tcx>,
        map: &mut FxHashMap<K, FnPtrLattice<'tcx>>,
        key: K,
        fns: &[Instance<'tcx>],
        max_fn_targets: usize,
    ) {
        let mut normalized = Vec::with_capacity(fns.len());
        for &inst in fns {
            if is_concrete_monomorphic(inst.args) {
                normalized.push(inst);
            } else if let ty::InstanceKind::Item(def_id) = inst.def
                && !tcx.is_closure_like(def_id)
            {
                normalized.push(polymorphic_instance(tcx, def_id).0);
            } else {
                map.insert(key, FnPtrLattice::Unknown);
                return;
            }
        }
        join_fn_known(map, key, &normalized, max_fn_targets);
    }

    /// Records the writes of one local function, closure, `static`, or `const` into closed
    /// statics and struct fields (including hand-rolled vtables like `bytes::Vtable`).
    fn scan_local_item(&mut self, def_id: DefId) {
        let tcx = self.tcx;
        let kind = tcx.def_kind(def_id);
        if is_analyzable_body_owner(tcx, def_id) {
            self.scan_mir_body(def_id, tcx.optimized_mir(def_id), false);
            return;
        }
        if matches!(
            kind,
            DefKind::Static { nested: false, .. } | DefKind::Const | DefKind::AssocConst
        ) && (!matches!(kind, DefKind::AssocConst) || !is_bodyless_trait_assoc(tcx, def_id))
            && !tcx.is_foreign_item(def_id)
        {
            if let DefKind::Static { mutability, .. } = kind {
                let (static_ty, _) = self.static_type_and_env(def_id);
                if !self.is_frozen_static(def_id, mutability, static_ty) {
                    // Already poisoned by `seed_local_statics`; never trust non-frozen MIR.
                    return;
                }
            }
            self.scan_mir_body(def_id, tcx.mir_for_ctfe(def_id), true);
        }
    }

    /// Scans one MIR body (`optimized_mir` or `mir_for_ctfe`) for writes into closed statics and
    /// closed struct fields, the same way for the local crate and for a dependency.
    fn scan_mir_body(&mut self, def_id: DefId, body: &Body<'tcx>, is_const_like: bool) {
        let tcx = self.tcx;
        // `#[derive(Clone)]` only copies existing fields from `&self` into a new `Self`
        // without introducing any new `fn_ptr` or `dyn` concrete types; scanning it with
        // an empty index would spuriously self-poison `#[derive(Clone)]` structs!
        if !is_const_like && is_derived_clone(tcx, def_id) {
            return;
        }
        let (instance, typing_env) = polymorphic_instance(tcx, def_id);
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

        let mut escapes = StaticEscapes {
            tcx,
            body,
            static_refs: &scanned.facts.static_refs,
            escaped: Vec::new(),
        };
        for (bb, bb_data) in body.basic_blocks.iter_enumerated() {
            escapes.visit_basic_block_data(bb, bb_data);
        }
        for static_did in escapes.escaped {
            self.poison_writable_static(static_did);
        }

        // A promoted constant (`&Vtable { poll: poll::<T>, .. }` that a function returns as a
        // `&'static Vtable`) writes the fields of the structs that it builds like any other body.
        if body.source.promoted.is_none() {
            for promoted in tcx.promoted_mir(def_id) {
                if self.builds_target_struct(promoted) {
                    self.scan_mir_body(def_id, promoted, true);
                }
            }
        }
    }

    /// Whether `body` builds a struct of the crate that the scan indexes.
    fn builds_target_struct(&self, body: &Body<'tcx>) -> bool {
        body.basic_blocks.iter().any(|bb_data| {
            bb_data.statements.iter().any(|stmt| {
                matches!(
                    &stmt.kind,
                    StatementKind::Assign(assign)
                        if matches!(
                            &assign.1,
                            Rvalue::Aggregate(kind, _)
                                if matches!(**kind, AggregateKind::Adt(adt_did, ..)
                                    if adt_did.krate == self.target_crate)
                        )
                )
            })
        })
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
        match rvalue {
            Rvalue::Ref(_, kind, borrowed) if kind.mutability().is_mut() => {
                self.poison_borrowed_fields(scanned.body, borrowed);
            }
            Rvalue::RawPtr(kind, borrowed) if kind.to_mutbl_lossy().is_mut() => {
                self.poison_borrowed_fields(scanned.body, borrowed);
            }
            _ => {}
        }
        // Aggregate construction: `MyStruct { cb: my_fn, handler: Box::new(x) }`
        if let Rvalue::Aggregate(kind, fields) = rvalue
            && let AggregateKind::Adt(adt_did, _vidx, _, _, _) = **kind
            && tcx.adt_def(adt_did).is_struct()
        {
            for (fidx, field_op) in fields.iter().enumerate() {
                if let Some(declared) = self.closed_field_ty(adt_did, fidx) {
                    self.record_field_write(scanned, (adt_did, fidx), declared, field_op, span);
                }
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
        let Some(declared) = self.closed_field_ty(adt_did, fidx) else {
            return;
        };
        let field = (adt_did, fidx);
        let source_ty = |op: &Operand<'tcx>| {
            let raw_ty = op.ty(scanned.body, tcx);
            instantiate_ty(tcx, scanned.instance, scanned.typing_env, raw_ty).unwrap_or(raw_ty)
        };
        match rvalue {
            Rvalue::Use(op, _) => self.record_field_write(scanned, field, declared, op, span),
            Rvalue::Cast(
                mir::CastKind::PointerCoercion(
                    ty::adjustment::PointerCoercion::ReifyFnPointer(_)
                    | ty::adjustment::PointerCoercion::ClosureFnPointer(_),
                    _,
                ),
                op,
                _,
            ) if is_direct_fn_ptr_ty(tcx, declared) => {
                if let Some(fns) = reified_fns(tcx, scanned.typing_env, source_ty(op), false) {
                    Self::join_table_fns(
                        tcx,
                        &mut self.tables.field_fns,
                        field,
                        fns.as_slice(),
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
                // The coercion makes the value of the field: its type is the target.
                if is_dyn_value_ty(tcx, declared) {
                    join_unsize_coercion(&mut self.tables.field_unsize, field, source_ty(op), fty);
                }
            }
            _ => {
                if is_direct_fn_ptr_ty(tcx, declared) {
                    self.tables.field_fns.insert(field, FnPtrLattice::Unknown);
                }
                if is_dyn_value_ty(tcx, declared) {
                    self.tables
                        .field_unsize
                        .insert(field, UnsizeLattice::Unknown);
                }
            }
        }
    }

    /// The write of `op` into the closed field `field` of the declared type `fty`.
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
                    if let Some(tys) = scanned.facts.place_unsize(p).and_then(UnsizeLattice::known)
                    {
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
                    if let Some(vtables) = f.known_vtables() {
                        join_unsize_known_slice(&mut self.tables.field_unsize, field, vtables);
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

    /// The writes of a call into a closed `static` cell (see [`StaticCellOp`]).
    fn scan_static_write(
        &mut self,
        scanned: &ScannedBody<'_, 'tcx>,
        bb_data: &BasicBlockData<'tcx>,
    ) {
        let tcx = self.tcx;
        let TerminatorKind::Call { func, args, .. } = &bb_data.terminator.kind else {
            return;
        };
        let Some(callee_did) = call_fn_def_id(func) else {
            return;
        };
        let Some(target_arg) = args.first() else {
            return;
        };
        let Some(op) = StaticCellOp::of(tcx, callee_did, || target_arg.node.ty(scanned.body, tcx))
        else {
            return;
        };
        let span = bb_data.terminator.source_info.span;
        // A write through a local that may point to several statics may write any of them.
        let Some(statics) = operand_statics(
            tcx,
            (scanned.instance, scanned.typing_env),
            &target_arg.node,
            &scanned.facts.static_refs,
            span,
            Refers::May,
        ) else {
            return;
        };
        // The functions that the call writes, none when they are unknown.
        let written = match op {
            StaticCellOp::Store { value_arg, .. } => {
                let Some(val_arg) = args.get(value_arg) else {
                    return;
                };
                let fns = operand_const_fns(
                    tcx,
                    scanned.instance,
                    scanned.typing_env,
                    &val_arg.node,
                    &scanned.facts,
                    span,
                );
                if fns.is_none() && is_null_or_none_constant(&val_arg.node) {
                    return;
                }
                fns
            }
            StaticCellOp::Init => {
                let Some(init_arg) = args.get(1) else {
                    return;
                };
                let init_ty = init_arg.node.ty(scanned.body, tcx);
                let init_ty = instantiate_ty(tcx, scanned.instance, scanned.typing_env, init_ty)
                    .unwrap_or(init_ty);
                resolve_fn_def_instance(tcx, scanned.typing_env, init_ty)
                    .and_then(|init_inst| self.return_fn_targets(init_inst, scanned.typing_env))
                    .map(Cow::Owned)
            }
            StaticCellOp::Load => return,
        };
        for &static_did in statics.as_slice() {
            if !self.is_closed_static(static_did) {
                continue;
            }
            match &written {
                Some(fns) => Self::join_table_fns(
                    tcx,
                    &mut self.tables.static_fns,
                    static_did,
                    fns,
                    self.max_fn_targets,
                ),
                None => {
                    self.tables
                        .static_fns
                        .insert(static_did, FnPtrLattice::Unknown);
                }
            }
        }
    }
}

/// The statics whose references a body uses other than through the receiver of a
/// [`StaticCellOp`], whose writes [`IndexBuilder::scan_static_write`] records, or by keeping them
/// in a local that refers to the same static, whose uses this checks in turn. Any other use (a
/// method of the cell that the scan does not know, a call that takes the reference, a write through
/// a raw pointer, a return, a field of an aggregate) may write any function into the static.
struct StaticEscapes<'a, 'tcx> {
    tcx: TyCtxt<'tcx>,
    body: &'a Body<'tcx>,
    /// The statics that each local may refer to.
    static_refs: &'a FxHashMap<Local, StaticRefs>,
    /// The statics found.
    escaped: Vec<DefId>,
}

impl<'a, 'tcx> StaticEscapes<'a, 'tcx> {
    /// The statics that the local `local` may refer to.
    fn local_statics(&self, local: Local) -> Option<OperandStatics<'a>> {
        let statics = self.static_refs.get(&local)?.may();
        (!statics.is_empty()).then_some(OperandStatics::Several(statics))
    }

    /// The statics that the local or constant `op` may refer to.
    fn operand_statics(&self, op: &Operand<'tcx>) -> Option<OperandStatics<'a>> {
        match op {
            Operand::Copy(src) | Operand::Move(src) => self.local_statics(src.local),
            Operand::Constant(c) => {
                const_static_def_id(self.tcx, c.const_).map(OperandStatics::One)
            }
            Operand::RuntimeChecks(_) => None,
        }
    }

    /// The statics that the place or constant that `rvalue` copies, borrows or casts may refer
    /// to, when `rvalue` keeps its pointer.
    fn copied_statics(&self, rvalue: &Rvalue<'tcx>) -> Option<OperandStatics<'a>> {
        match rvalue {
            Rvalue::Use(op, _)
            | Rvalue::Cast(
                mir::CastKind::PtrToPtr | mir::CastKind::FnPtrToPtr | mir::CastKind::Transmute,
                op,
                _,
            ) => self.operand_statics(op),
            Rvalue::Ref(_, _, src) | Rvalue::RawPtr(_, src) | Rvalue::CopyForDeref(src) => {
                self.local_statics(src.local)
            }
            _ => None,
        }
    }
}

impl<'tcx> Visitor<'tcx> for StaticEscapes<'_, 'tcx> {
    fn visit_assign(&mut self, place: &Place<'tcx>, rvalue: &Rvalue<'tcx>, location: Location) {
        // The copy of a reference into a local that the facts of the body tie to the same
        // statics, whose uses this checks in turn.
        if place.projection.is_empty()
            && place.local != mir::RETURN_PLACE
            && let Some(copied) = self.copied_statics(rvalue)
            && let Some(kept) = self.local_statics(place.local)
            && copied
                .as_slice()
                .iter()
                .all(|static_did| kept.as_slice().contains(static_did))
        {
            return;
        }
        self.super_assign(place, rvalue, location);
    }

    fn visit_terminator(&mut self, terminator: &Terminator<'tcx>, location: Location) {
        match &terminator.kind {
            TerminatorKind::Call {
                func,
                args,
                destination,
                ..
            } if let Some(callee_did) = call_fn_def_id(func)
                && let Some(receiver) = args.first()
                && self.operand_statics(&receiver.node).is_some()
                && StaticCellOp::of(self.tcx, callee_did, || {
                    receiver.node.ty(self.body, self.tcx)
                })
                .is_some() =>
            {
                for arg in &args[1..] {
                    self.visit_operand(&arg.node, location);
                }
                self.visit_place(
                    destination,
                    PlaceContext::MutatingUse(MutatingUseContext::Call),
                    location,
                );
            }
            TerminatorKind::InlineAsm { operands, .. } => {
                for operand in operands {
                    if let InlineAsmOperand::SymStatic { def_id } = operand {
                        self.escaped.push(*def_id);
                    }
                }
                self.super_terminator(terminator, location);
            }
            _ => self.super_terminator(terminator, location),
        }
    }

    fn visit_local(&mut self, local: Local, context: PlaceContext, _location: Location) {
        // Storage markers and a store into the local itself do not use the reference it holds.
        let overwrites = matches!(
            context,
            PlaceContext::MutatingUse(
                MutatingUseContext::Store
                    | MutatingUseContext::Call
                    | MutatingUseContext::AsmOutput
                    | MutatingUseContext::Yield
            )
        );
        if context.is_use()
            && !overwrites
            && let Some(statics) = self.local_statics(local)
        {
            self.escaped.extend_from_slice(statics.as_slice());
        }
    }

    fn visit_const_operand(&mut self, constant: &ConstOperand<'tcx>, _location: Location) {
        if let Some(static_did) = const_static_def_id(self.tcx, constant.const_) {
            self.escaped.push(static_did);
        }
    }
}
