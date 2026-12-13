//! Shared compiler-query and MIR helpers internal to `heapguard-rustc`.

use heapguard_analysis::{FunctionNode, LocalEffectFact};
use heapguard_models::AbstractSize;
use heapguard_report::CachedFunctionSummary;
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{CrateNum, DefId};
use rustc_middle::mir::{self, Operand, Place};
use rustc_middle::ty::{
    self, EarlyBinder, GenericArgs, Instance, IsRigid, Ty, TyCtxt, TyKind, TypeVisitable,
    TypeVisitableExt, TypingEnv, Unnormalized,
};
use rustc_span::sym;

/// Returns true if `def_id` belongs to `core`, `alloc`, or `std`.
pub(crate) fn is_stdlib_crate(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    matches!(
        tcx.crate_name(def_id.krate).as_str(),
        "core" | "alloc" | "std"
    )
}

/// Returns true if `def_id` belongs to `hashbrown`, the hash table behind the `HashMap` of the
/// standard library and behind `indexmap`: the models describe its probes.
pub(crate) fn is_hashbrown_crate(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    tcx.crate_name(def_id.krate).as_str() == "hashbrown"
}

/// Returns true if `def_id` belongs to `proc_macro`.
pub(crate) fn is_proc_macro_crate(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    tcx.crate_name(def_id.krate).as_str() == "proc_macro"
}

/// Returns true if `krate` is one of the compiler sysroot crates (`core`, `alloc`, `std`, or
/// `proc_macro`).
pub(crate) fn is_sysroot_crate(tcx: TyCtxt<'_>, krate: CrateNum) -> bool {
    matches!(
        tcx.crate_name(krate).as_str(),
        "core" | "alloc" | "std" | "proc_macro"
    )
}

/// Returns true if `def_id` belongs to `core` or `std`.
pub(crate) fn is_core_or_std_crate(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    matches!(tcx.crate_name(def_id.krate).as_str(), "core" | "std")
}

/// Returns true if `def_id` belongs to `alloc` or `std`.
pub(crate) fn is_alloc_or_std_crate(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    matches!(tcx.crate_name(def_id.krate).as_str(), "alloc" | "std")
}

/// Returns true if `def_id` cannot be named or written from outside its defining crate
/// (any item of a local binary, a non-exported local library item, or a non-public external item).
pub(crate) fn is_private_in_defining_crate(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    if let Some(local_id) = def_id.as_local() {
        tcx.entry_fn(()).is_some() || !tcx.effective_visibilities(()).is_exported(local_id)
    } else {
        !tcx.visibility(def_id).is_public()
    }
}

/// Returns true if `adt` is `Box`, `Arc`, or `Rc`.
pub(crate) fn is_smart_ptr_adt(tcx: TyCtxt<'_>, adt: ty::AdtDef<'_>) -> bool {
    adt.is_box()
        || tcx.is_diagnostic_item(sym::Arc, adt.did())
        || tcx.is_diagnostic_item(sym::Rc, adt.did())
}

/// Returns true if `adt_did` is `std::sync::LazyLock` or `core::cell::LazyCell`.
pub(crate) fn is_lazy_cell_adt(tcx: TyCtxt<'_>, adt_did: DefId) -> bool {
    is_core_or_std_crate(tcx, adt_did)
        && tcx
            .opt_item_name(adt_did)
            .is_some_and(|n| matches!(n.as_str(), "LazyLock" | "LazyCell"))
}

/// Returns true if `adt_did` is `core::fmt::Formatter` (or its `std` re-export).
pub(crate) fn is_formatter_adt(tcx: TyCtxt<'_>, adt_did: DefId) -> bool {
    is_core_or_std_crate(tcx, adt_did)
        && tcx
            .opt_item_name(adt_did)
            .is_some_and(|n| n.as_str() == "Formatter")
}

/// Canonical cache key (`<crate><verbose_def_path>`) invariant across `pub use` re-exports.
pub(crate) fn canonical_def_key(tcx: TyCtxt<'_>, def_id: DefId) -> String {
    let krate = tcx.crate_name(def_id.krate);
    let path = tcx.def_path(def_id).to_string_no_crate_verbose();
    format!("{krate}{path}")
}

/// Returns true if `kind` is a function/method/closure/coroutine that owns an analyzable MIR body.
pub(crate) fn is_analyzable_body_kind(kind: DefKind) -> bool {
    matches!(
        kind,
        DefKind::Fn | DefKind::AssocFn | DefKind::Closure | DefKind::SyntheticCoroutineBody
    )
}

/// Returns true if `def_id` is a function/method/closure/coroutine with available MIR.
pub(crate) fn is_analyzable_body_owner(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    tcx.is_mir_available(def_id) && is_analyzable_body_kind(tcx.def_kind(def_id))
}

/// Returns true if `value` contains no generic parameters, inference variables, placeholders,
/// escaping bound variables, or type errors — so it is safe to evaluate or query under
/// `TypingEnv::fully_monomorphized()`.
pub(crate) fn is_concrete_monomorphic<'tcx, T: TypeVisitable<TyCtxt<'tcx>>>(value: T) -> bool {
    !value.has_param()
        && !value.has_infer()
        && !value.has_placeholders()
        && !value.has_escaping_bound_vars()
        && !value.references_error()
}

/// Unwraps a closure-to-fn-ptr shim (`InstanceKind::Shim` with first type argument
/// `TyKind::Closure(did, cargs)`) into its underlying closure `Instance`.
pub(crate) fn unwrap_closure_shim(inst: Instance<'_>) -> Instance<'_> {
    if matches!(inst.def, ty::InstanceKind::Shim(..))
        && let Some(first_ty) = inst.args.types().next()
        && let TyKind::Closure(closure_did, closure_args) = first_ty.kind()
    {
        Instance::new_raw(*closure_did, *closure_args)
    } else {
        inst
    }
}

/// Instantiate and normalize a MIR type inside `instance`.
pub(crate) fn instantiate_ty<'tcx>(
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

/// Selects `TypingEnv::fully_monomorphized()` when `args` is concrete/monomorphic, otherwise
/// `fallback_env`. Also returns whether `args` is monomorphic.
pub(crate) fn resolve_env<'tcx>(
    args: GenericArgs<'tcx>,
    fallback_env: TypingEnv<'tcx>,
) -> (TypingEnv<'tcx>, bool) {
    let is_mono = is_concrete_monomorphic(args);
    let env = if is_mono {
        TypingEnv::fully_monomorphized()
    } else {
        fallback_env
    };
    (env, is_mono)
}

/// The associated item of `trait_def_id` named `name`.
pub(crate) fn assoc_named(tcx: TyCtxt<'_>, trait_def_id: DefId, name: &str) -> Option<DefId> {
    tcx.associated_item_def_ids(trait_def_id)
        .iter()
        .copied()
        .find(|&def_id| tcx.item_name(def_id).as_str() == name)
}

/// Instantiated function signature of `instance` with bound regions erased.
pub(crate) fn instantiated_fn_sig<'tcx>(
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
) -> ty::FnSig<'tcx> {
    tcx.instantiate_bound_regions_with_erased(
        tcx.fn_sig(instance.def_id())
            .instantiate(tcx, instance.args)
            .skip_normalization(),
    )
}

/// Normalizes the associated-type projection `<self_ty>::item`, returning `None` if it remains an
/// unnormalized alias or fails to resolve.
pub(crate) fn normalize_projection<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    assoc_item: DefId,
    self_ty: Ty<'tcx>,
) -> Option<Ty<'tcx>> {
    let proj = Ty::new_projection(tcx, IsRigid::No, assoc_item, [self_ty]);
    tcx.try_normalize_erasing_regions(typing_env, Unnormalized::new(proj))
        .ok()
        .filter(|normalized| !matches!(normalized.kind(), TyKind::Alias(..)))
}

/// Returns the `DefId` of a direct `FnDef` call operand.
pub(crate) fn call_fn_def_id(func: &Operand<'_>) -> Option<DefId> {
    if let Operand::Constant(c) = func
        && let TyKind::FnDef(def_id, _) = c.const_.ty().kind()
    {
        return Some(*def_id);
    }
    None
}

/// Returns the `DefPath` string of a direct `FnDef` call operand.
pub(crate) fn call_func_def_path<'tcx>(tcx: TyCtxt<'tcx>, func: &Operand<'tcx>) -> Option<String> {
    call_fn_def_id(func).map(|did| tcx.def_path_str(did))
}

/// Returns the plain `mir::Local` if `op` is a `Copy` or `Move` with no projections.
pub(crate) fn operand_plain_local(op: &Operand<'_>) -> Option<mir::Local> {
    match op {
        Operand::Copy(Place { local, projection }) | Operand::Move(Place { local, projection })
            if projection.is_empty() =>
        {
            Some(*local)
        }
        _ => None,
    }
}

/// Returns true if `place` has no projection or only a single leading dereference (`*_x`).
pub(crate) fn is_plain_or_deref_place(place: &Place<'_>) -> bool {
    place.projection.is_empty()
        || matches!(place.projection.as_slice(), [mir::ProjectionElem::Deref])
}

/// Extracts the constant length `N` of a fixed-size array type (`[T; N]` or `&[T; N]`).
pub(crate) fn const_array_len<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> Option<u64> {
    if let TyKind::Array(_, len_const) = ty.peel_refs().kind()
        && is_concrete_monomorphic(*len_const)
    {
        return len_const.try_to_target_usize(tcx);
    }
    None
}

/// Hydrates a `CallGraph` `FunctionNode` from a cross-crate or workspace-CHA cached summary,
/// preserving exact hot/cold effects, transitive call-edge depth, and `AllocationKind::Unknown`.
pub(crate) fn apply_cached_summary(node: &mut FunctionNode, cached: &CachedFunctionSummary) {
    node.is_model_derived = true;
    node.local_effects = cached.effects;
    node.local_hot_effects = cached.hot_effects;
    node.cached_call_edges = Some(cached.call_edges);
    node.local_extended |= cached.extended_effects;
    if !cached.effects.is_allocation_free() {
        node.local_fact = Some(LocalEffectFact {
            kind: cached.effects.classify(cached.call_edges > 0),
            size: AbstractSize::Unknown,
            predicate: cached.predicate.clone(),
            witness_tail: cached.witness_frames.clone(),
        });
    }
}
