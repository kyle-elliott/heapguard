//! Shared compiler-query and MIR helpers internal to `heapguard-rustc`.

use heapguard_analysis::{
    CallGraph, FrameName, LocalEffectFact, LocalExtendedFact, LocalUnknownFact, NodeId,
    WitnessFrame,
};
use heapguard_models::{AbstractSize, UnresolvedReason};
use heapguard_report::{CachedCondition, CachedConditionSite, CachedFunctionSummary};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{CrateNum, DefId};
use rustc_middle::mir::{self, Body, Operand, Place};
use rustc_middle::ty::{
    self, EarlyBinder, GenericArgs, Instance, IsRigid, Ty, TyCtxt, TyKind, TypeVisitable,
    TypeVisitableExt, TypingEnv, Unnormalized,
};
use rustc_span::{Symbol, sym};

/// A crate of the compiler's sysroot whose items the analysis knows by their own crate: the
/// standard library (`core`, `alloc`, `std`) and `proc_macro`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SysrootCrate {
    /// `core`.
    Core,
    /// `alloc`.
    Alloc,
    /// `std`.
    Std,
    /// `proc_macro`.
    ProcMacro,
}

impl SysrootCrate {
    /// Every sysroot crate.
    const ALL: [Self; 4] = [Self::Core, Self::Alloc, Self::Std, Self::ProcMacro];

    /// The sysroot crate that `krate` is, if any.
    pub(crate) fn of(tcx: TyCtxt<'_>, krate: CrateNum) -> Option<Self> {
        let name = tcx.crate_name(krate);
        Self::ALL.into_iter().find(|sysroot| sysroot.name() == name)
    }

    /// The name of the crate.
    pub(crate) fn name(self) -> Symbol {
        match self {
            Self::Core => sym::core,
            Self::Alloc => sym::alloc,
            Self::Std => sym::std,
            Self::ProcMacro => sym::proc_macro,
        }
    }

    /// Whether the crate belongs to the standard library: any but `proc_macro`.
    pub(crate) fn is_stdlib(self) -> bool {
        self != Self::ProcMacro
    }
}

/// Returns true if `def_id` belongs to `core`, `alloc`, or `std`.
pub(crate) fn is_stdlib_crate(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    SysrootCrate::of(tcx, def_id.krate).is_some_and(SysrootCrate::is_stdlib)
}

/// Returns true if `krate` is one of the [`SysrootCrate`]s.
pub(crate) fn is_sysroot_crate(tcx: TyCtxt<'_>, krate: CrateNum) -> bool {
    SysrootCrate::of(tcx, krate).is_some()
}

/// Returns true if `def_id` belongs to `core` or `std`.
pub(crate) fn is_core_or_std_crate(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    matches!(
        SysrootCrate::of(tcx, def_id.krate),
        Some(SysrootCrate::Core | SysrootCrate::Std)
    )
}

/// Returns true if `def_id` belongs to `alloc` or `std`.
pub(crate) fn is_alloc_or_std_crate(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    matches!(
        SysrootCrate::of(tcx, def_id.krate),
        Some(SysrootCrate::Alloc | SysrootCrate::Std)
    )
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

/// The ADT that the impl of the method `def_id` is for, when it is an inherent method of one.
pub(crate) fn self_adt_of_method(tcx: TyCtxt<'_>, def_id: DefId) -> Option<DefId> {
    let impl_id = tcx.inherent_impl_of_assoc(def_id)?;
    match tcx
        .type_of(impl_id)
        .instantiate_identity()
        .skip_normalization()
        .kind()
    {
        TyKind::Adt(adt, _) => Some(adt.did()),
        _ => None,
    }
}

/// Whether `adt` is an atomic type of `core::sync::atomic` (`AtomicPtr`, `AtomicUsize`,
/// `Atomic<T>`): an ADT of `core` named `Atomic*` in the module `atomic` of the module `sync`.
pub(crate) fn is_atomic_adt(tcx: TyCtxt<'_>, adt: DefId) -> bool {
    let named = |def_id: DefId, name: Symbol| tcx.opt_item_name(def_id) == Some(name);
    tcx.crate_name(adt.krate) == sym::core
        && tcx
            .opt_item_name(adt)
            .is_some_and(|name| name.as_str().starts_with("Atomic"))
        && tcx.opt_parent(adt).is_some_and(|atomic| {
            named(atomic, sym::atomic)
                && tcx
                    .opt_parent(atomic)
                    .is_some_and(|sync| named(sync, sym::sync))
        })
}

/// Whether `adt` is `std::sync::OnceLock` or `core::cell::OnceCell`.
pub(crate) fn is_once_cell_adt(tcx: TyCtxt<'_>, adt: DefId) -> bool {
    let Some(name) = tcx.opt_item_name(adt) else {
        return false;
    };
    let krate = tcx.crate_name(adt.krate);
    match name.as_str() {
        "OnceLock" => krate == sym::std,
        "OnceCell" => krate == sym::core,
        _ => false,
    }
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

/// Whether the constant `value` may be evaluated under the typing environment of the body that
/// uses it: it holds no inference variables, placeholders, escaping bound variables or type
/// errors. It may hold the generic parameters of that body: a promoted constant of a generic
/// function (`&KEY` in `fn f<F>()`) has them as its arguments, and evaluates when its value does
/// not depend on them; the compiler answers `TooGeneric` when it does.
pub(crate) fn is_evaluable_const<'tcx, T: TypeVisitable<TyCtxt<'tcx>>>(value: T) -> bool {
    !value.has_infer()
        && !value.has_placeholders()
        && !value.has_escaping_bound_vars()
        && !value.references_error()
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

/// Whether `inst` is a compiler intrinsic (`Intrinsic` or `LlvmIntrinsic`): its call allocates
/// nothing.
pub(crate) fn is_intrinsic(inst: Instance<'_>) -> bool {
    matches!(
        inst.def,
        ty::InstanceKind::Intrinsic(_) | ty::InstanceKind::LlvmIntrinsic(_)
    )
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

/// The `Self` type of the trait object that the unsizing coercion of `source` to `target` makes:
/// the type that becomes `dyn Trait` ([`unsized_pointees`]). `None` when the coercion makes no
/// trait object of a concrete type: an unsizing to a slice or `str`, or of a trait object to
/// another.
pub(crate) fn unsized_self_ty<'tcx>(source: Ty<'tcx>, target: Ty<'tcx>) -> Option<Ty<'tcx>> {
    unsized_pointees(source, target)
        .and_then(|(source, _)| (!matches!(source.kind(), TyKind::Dynamic(..))).then_some(source))
}

/// The type that the unsizing coercion of `source` to `target` makes a trait object of, and that
/// trait object, found by walking both pointer types in step down to the `dyn` (`&F` and
/// `dyn Trait` for `&&F` to `&dyn Trait`, `F` for `Pin<Box<F>>` to `Pin<Box<dyn Trait>>`); the
/// first is itself a trait object for an upcast. `None` for an unsizing to a slice or `str`.
pub(crate) fn unsized_pointees<'tcx>(
    source: Ty<'tcx>,
    target: Ty<'tcx>,
) -> Option<(Ty<'tcx>, Ty<'tcx>)> {
    match (source.kind(), target.kind()) {
        (_, TyKind::Dynamic(..)) => Some((source, target)),
        (
            TyKind::Ref(_, source, _) | TyKind::RawPtr(source, _),
            TyKind::Ref(_, target, _) | TyKind::RawPtr(target, _),
        ) => unsized_pointees(*source, *target),
        (TyKind::Adt(source_adt, source_args), TyKind::Adt(target_adt, target_args))
            if source_adt == target_adt =>
        {
            let (source, target) = source_args
                .types()
                .zip(target_args.types())
                .find(|(source, target)| source != target)?;
            unsized_pointees(source, target)
        }
        _ => None,
    }
}

/// The polymorphic instance of `def_id`, whose arguments are its own parameters
/// (`GenericArgs::identity_for_item`), and the typing environment of its declaration, where those
/// parameters are in scope: the instance that stands for every instance of a generic function, a
/// generic impl's method that a call does not determine, or a trait's default method.
///
/// On a closure, the identity arguments make its kind, signature and upvar types raw parameters:
/// such an instance serves the analysis of the closure's own body, but not as a function value
/// whose signature a call matches.
pub(crate) fn polymorphic_instance(
    tcx: TyCtxt<'_>,
    def_id: DefId,
) -> (Instance<'_>, TypingEnv<'_>) {
    (
        Instance::new_raw(def_id, GenericArgs::identity_for_item(tcx, def_id)),
        TypingEnv::non_body_analysis(tcx, def_id),
    )
}

/// Whether `args` of `def_id` are the arguments of its [`polymorphic_instance`] up to their
/// regions, which a call erases: the instance of a call that stands for the definition itself
/// (`S::<'_>::copy` for `S::<'a>::copy`). Of a closure, coroutine or coroutine closure, the
/// arguments of its parent decide: they determine its signature and captures.
pub(crate) fn is_definition_up_to_regions<'tcx>(
    tcx: TyCtxt<'tcx>,
    def_id: DefId,
    args: GenericArgs<'tcx>,
) -> bool {
    let identity = GenericArgs::identity_for_item(tcx, def_id);
    let decisive = if tcx.is_closure_like(def_id) {
        tcx.generics_of(def_id).parent_count
    } else {
        identity.len()
    };
    args.len() == identity.len()
        && args
            .iter()
            .zip(identity.iter())
            .take(decisive)
            .all(|(arg, own)| {
                arg == own || (arg.as_region().is_some() && own.as_region().is_some())
            })
}

/// The typing environment of `inst` when it is a [`polymorphic_instance`] of a generic item: its
/// parameters belong to the declaration of `inst`, not to a caller's environment.
pub(crate) fn identity_instance_env<'tcx>(
    tcx: TyCtxt<'tcx>,
    inst: Instance<'tcx>,
) -> Option<TypingEnv<'tcx>> {
    (inst.args.has_param() && inst.args == GenericArgs::identity_for_item(tcx, inst.def_id()))
        .then(|| TypingEnv::non_body_analysis(tcx, inst.def_id()))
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

/// Normalizes the associated-type projection `<self_ty>::item` as [`normalize_projection`] does,
/// but keeps a projection that a type parameter decides (`<I as IntoIterator>::IntoIter`), which
/// each instance resolves.
pub(crate) fn normalize_projection_of_params<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    assoc_item: DefId,
    self_ty: Ty<'tcx>,
) -> Option<Ty<'tcx>> {
    let proj = Ty::new_projection(tcx, IsRigid::No, assoc_item, [self_ty]);
    tcx.try_normalize_erasing_regions(typing_env, Unnormalized::new(proj))
        .ok()
        .filter(|normalized| {
            !matches!(normalized.kind(), TyKind::Alias(..)) || normalized.has_non_region_param()
        })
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

/// The predecessors of each block of `body`, by block index, over its normal edges: those between
/// blocks outside unwinding, so a cleanup block has no predecessor and is none.
pub(crate) fn normal_predecessors(body: &Body<'_>) -> Vec<Vec<usize>> {
    let blocks = &body.basic_blocks;
    let mut preds = vec![Vec::new(); blocks.len()];
    for (bb, data) in blocks.iter_enumerated() {
        if data.is_cleanup {
            continue;
        }
        for succ in data.terminator.successors() {
            if !blocks[succ].is_cleanup {
                preds[succ.as_usize()].push(bb.as_usize());
            }
        }
    }
    preds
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
/// preserving exact hot/cold effects, transitive call-edge depth, `AllocationKind::Unknown`, and
/// the path to its unknown when the primary witness leads to an allocation. These are the
/// effects of the function under its conditions, which the walk settles with the arguments of
/// the instance or folds into an unknown ([`fold_cached_conditions`]).
pub(crate) fn apply_cached_summary(
    graph: &mut CallGraph,
    node_id: NodeId,
    cached: &CachedFunctionSummary,
) {
    let tail =
        (!cached.effects.is_allocation_free()).then(|| cached.witness_tail(&mut graph.names));
    let unknown = cached.unknown.as_ref().map(|unknown| {
        let (head_span, witness_tail) = unknown.witness_tail(&mut graph.names);
        LocalUnknownFact {
            condition: unknown.condition.clone(),
            head_span,
            witness_tail,
            call_edges: unknown.call_edges,
            cold: unknown.cold,
        }
    });
    let contracts = cached.contract_ids(&mut graph.contracts);
    let extended_facts = cached
        .extended_witnesses
        .iter()
        .map(|witness| {
            let (head_span, witness_tail) = witness.witness_tail(&mut graph.names);
            LocalExtendedFact {
                effect: witness.effect,
                head_span,
                witness_tail,
                call_edges: witness.call_edges,
                cold: witness.cold,
            }
        })
        .collect();
    let node = graph.node_mut(node_id);
    node.contracts = contracts;
    node.local_unknown = unknown;
    node.local_extended_facts = extended_facts;
    node.is_model_derived = true;
    node.local_effects = cached.effects;
    node.local_hot_effects = cached.hot_effects;
    node.cached_call_edges = Some(cached.call_edges);
    node.local_extended |= cached.extended_effects;
    if let Some((head_span, witness_tail)) = tail {
        node.local_fact = Some(LocalEffectFact {
            kind: cached.effects.classify(cached.call_edges > 0),
            size: AbstractSize::Unknown,
            predicate: cached.predicate.clone(),
            head_span,
            witness_tail,
        });
    }
}

/// Makes the conditions of `cached`, the summary of the node `node_id` that
/// [`apply_cached_summary`] hydrated, unknowns of the node for `reason`: a node that cannot
/// settle them, as it has no instance arguments (an impl of the closed-world index) or the walk
/// never reached it. The unknown is the path of the summary to its first condition (named by its
/// text in `conditions`), unless the node has a shorter one.
pub(crate) fn fold_cached_conditions(
    graph: &mut CallGraph,
    node_id: NodeId,
    cached: &CachedFunctionSummary,
    conditions: &[CachedCondition],
    reason: UnresolvedReason,
) {
    let Some(site) = cached
        .conditions
        .iter()
        .min_by_key(|site| (site.cold, site.call_edges))
    else {
        return;
    };
    let condition = condition_unknown(graph, cached, site, conditions, reason);
    let node = graph.node_mut(node_id);
    if node.local_unknown.as_ref().is_none_or(|unknown| {
        (condition.cold, condition.call_edges) < (unknown.cold, unknown.call_edges)
    }) {
        node.local_unknown = Some(condition);
    }
    node.local_effects.incomplete = true;
    if let Some(hot) = &mut node.local_hot_effects
        && cached.conditions.iter().any(|site| !site.cold)
    {
        hot.incomplete = true;
    }
}

/// The condition `site` of the summary `cached`, whose conditions are `conditions`, as an unknown
/// for `reason` of the node of the summary: the path of the summary, then the call through the
/// type parameters.
fn condition_unknown(
    graph: &mut CallGraph,
    cached: &CachedFunctionSummary,
    site: &CachedConditionSite,
    conditions: &[CachedCondition],
    reason: UnresolvedReason,
) -> LocalUnknownFact {
    let (head_span, mut witness_tail) = cached.condition_witness_tail(site, &mut graph.names);
    if let Some(condition) = conditions.get(site.condition as usize) {
        let name = graph.names.intern_owned(&condition.text);
        witness_tail.push(WitnessFrame::named(FrameName::Unresolved(name, reason)));
    }
    LocalUnknownFact {
        condition: reason.to_predicate(),
        head_span,
        witness_tail,
        call_edges: site.call_edges,
        cold: site.cold,
    }
}
