//! Class Hierarchy Analysis (CHA) for `dyn Trait` devirtualization.
//!
//! Two layers:
//! - **Layer 3A (Automatic, 100% open-world sound):** Resolves `InstanceKind::Virtual` calls
//!   for local traits closed by Rust privacy (private / `pub(crate)` traits, sealed `pub` traits
//!   with a non-exported local supertrait, or any local trait inside a binary crate).
//! - **Layer 3B (Opt-in `--closed-world` workspace CHA):** Exports local trait-impl summaries
//!   into `CrateSummaryCache` and resolves cross-crate `Virtual` calls against a merged
//!   `WorkspaceChaIndex`: the traits that a workspace crate defines, except user `--open-trait`
//!   patterns. The impls that the crate under analysis sees join its call graph; the cached
//!   summaries of the index stand for the impls of the other workspace crates.

use crate::rustc_util::{
    canonical_def_key, is_private_in_defining_crate, is_smart_ptr_adt, is_sysroot_crate,
    resolve_env,
};
use heapguard_analysis::{AnalysisResult, CallGraph, IncompleteReason, NodeId};
use heapguard_models::{AbstractPredicate, EffectSummary, ExtendedEffects};
use heapguard_report::{CachedFunctionSummary, TraitImplSummary};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def_id::{DefId, LOCAL_CRATE, LocalDefId};
use rustc_middle::ty::{
    self, GenericArg, GenericArgKind, GenericArgs, Instance, InstanceKind, Ty, TyCtxt, TyKind,
    TypeVisitableExt, TypingEnv,
};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum concrete impls for Layer 3A live-MIR CHA (keeps intra-crate graph bounded).
pub const MAX_LOCAL_CHA_TARGETS: usize = 64;
/// Maximum concrete impls for Layer 3B cached-summary workspace CHA.
pub const MAX_WORKSPACE_CHA_TARGETS: usize = 256;

/// Returns true if `trait_def_id` is a trait whose complete set of implementations is guaranteed
/// by Rust's privacy/coherence rules to live inside its defining crate:
/// 1. Local trait in a binary crate (`entry_fn().is_some()`), OR
/// 2. Local trait that is not publicly exported (`!effective_visibilities.is_exported`), or has a
///    transitive non-exported local supertrait (sealed-trait pattern), OR
/// 3. External non-stdlib trait that is non-public (`!tcx.visibility(did).is_public()`), or has a
///    transitive non-public supertrait in its defining crate (sealed external trait).
#[must_use]
pub fn is_closed_local_trait(tcx: TyCtxt<'_>, trait_def_id: DefId) -> bool {
    if is_sysroot_crate(tcx, trait_def_id.krate) {
        return false;
    }
    let def_krate = trait_def_id.krate;
    if is_private_in_defining_crate(tcx, trait_def_id) {
        return true;
    }
    // Check sealed-trait pattern transitively within the trait's defining crate: any reachable
    // supertrait in the same crate that is non-public/non-exported seals the trait against
    // external implementations.
    let mut visited = FxHashSet::default();
    let mut stack = vec![trait_def_id];
    while let Some(cur) = stack.pop() {
        if !visited.insert(cur) {
            continue;
        }
        for (clause, _) in tcx.explicit_super_clauses_of(cur).skip_binder() {
            if let Some(trait_pred) = clause.as_trait_clause() {
                let super_did = trait_pred.skip_binder().def_id();
                if super_did.krate == def_krate {
                    if is_private_in_defining_crate(tcx, super_did) {
                        return true;
                    }
                    stack.push(super_did);
                }
            }
        }
    }
    false
}

/// Returns true if `item_did`'s `clauses_of` requires `Param(param_idx): required_trait`.
fn has_param_trait_bound(
    tcx: TyCtxt<'_>,
    item_did: DefId,
    required_trait: DefId,
    param_idx: u32,
) -> bool {
    tcx.clauses_of(item_did).clauses.iter().any(|(pred, _)| {
        pred.as_trait_clause().is_some_and(|trait_pred| {
            let tpred = trait_pred.skip_binder();
            tpred.def_id() == required_trait
                && matches!(tpred.self_ty().kind(), TyKind::Param(p) if p.index == param_idx)
        })
    })
}

/// How an impl of a trait takes part in class hierarchy analysis.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ImplClass {
    /// An impl for a type parameter or an associated-type projection (`impl<T> Trait for T`): any
    /// type may implement the trait through it, so it keeps the trait open.
    OpenBlanket,
    /// A delegating impl such as `impl<T: Trait + ?Sized> Trait for &T | &mut T | Box<T> |
    /// Arc<T> | Rc<T>`. A method that it overrides forwards to the impl of `T`, so it adds no
    /// implementation of that method; a default method that it inherits runs the trait's default
    /// body with the wrapper as `Self`, an implementation like that of a generic impl, whose
    /// parameter the call does not determine.
    Delegating,
    /// Any other impl.
    Concrete,
}

impl ImplClass {
    /// The class of the impl `impl_def_id` of the trait `trait_def_id`.
    fn of(tcx: TyCtxt<'_>, trait_def_id: DefId, impl_def_id: DefId) -> Self {
        let self_ty = tcx.impl_trait_ref(impl_def_id).skip_binder().self_ty();
        if matches!(self_ty.kind(), TyKind::Param(_) | TyKind::Alias(..)) {
            Self::OpenBlanket
        } else if unwrap_delegating_wrapper_param(tcx, self_ty).is_some_and(|param_idx| {
            has_param_trait_bound(tcx, impl_def_id, trait_def_id, param_idx)
        }) {
            Self::Delegating
        } else {
            Self::Concrete
        }
    }

    /// Whether the impl `impl_def_id` of this class forwards the trait method `method` to another
    /// impl: a delegating impl forwards the methods that it overrides.
    fn forwards(self, tcx: TyCtxt<'_>, impl_def_id: DefId, method: DefId) -> bool {
        self == Self::Delegating
            && tcx
                .impl_item_implementor_ids(impl_def_id)
                .contains_key(&method)
    }
}

/// The impls of the trait `trait_def_id` that the crate under analysis sees (its own and those of
/// its dependencies), with their classes.
fn visible_trait_impls(
    tcx: TyCtxt<'_>,
    trait_def_id: DefId,
) -> impl Iterator<Item = (DefId, ImplClass)> {
    let trait_impls = tcx.trait_impls_of(trait_def_id);
    trait_impls
        .blanket_impls()
        .iter()
        .chain(trait_impls.non_blanket_impls().values().flatten())
        .map(move |&impl_def_id| (impl_def_id, ImplClass::of(tcx, trait_def_id, impl_def_id)))
}

/// The traits outside the sysroot that the local crate implements, each with its local impls and
/// their classes: the impls that `CrateSummaryCache.trait_impls` exports for `--closed-world`.
fn local_trait_impls(
    tcx: TyCtxt<'_>,
) -> impl Iterator<Item = (DefId, impl Iterator<Item = (DefId, ImplClass)>)> {
    tcx.all_local_trait_impls(())
        .iter()
        .filter(move |(trait_def_id, _)| !is_sysroot_crate(tcx, trait_def_id.krate))
        .map(move |(&trait_def_id, impl_ids)| {
            let impls = impl_ids.iter().map(move |impl_id| {
                let impl_def_id = impl_id.to_def_id();
                (impl_def_id, ImplClass::of(tcx, trait_def_id, impl_def_id))
            });
            (trait_def_id, impls)
        })
}

fn unwrap_delegating_wrapper_param<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> Option<u32> {
    match ty.kind() {
        TyKind::Ref(_, inner, _) => match inner.kind() {
            TyKind::Param(p) => Some(p.index),
            _ => None,
        },
        TyKind::Adt(adt, args) => {
            if is_smart_ptr_adt(tcx, *adt)
                && let Some(inner) = args.types().next()
                && let TyKind::Param(p) = inner.kind()
            {
                return Some(p.index);
            }
            None
        }
        _ => None,
    }
}

/// Layer 3A: Attempt to resolve all concrete implementing method instances for a local
/// closed-by-privacy trait method call.
///
/// Returns `Some(vec![(instance, typing_env, is_mono), ...])` ONLY when the complete
/// closed set of concrete implementations can be soundly enumerated and resolved; returns
/// `None` if the trait is open, has an open blanket impl, has a generic impl whose method the
/// call does not determine (a delegating impl that inherits the method is one), exceeds
/// `MAX_LOCAL_CHA_TARGETS`, or any impl fails to resolve cleanly.
pub fn resolve_local_cha_targets<'tcx>(
    tcx: TyCtxt<'tcx>,
    callee_def_id: DefId,
    callee_args: GenericArgs<'tcx>,
    caller_typing_env: TypingEnv<'tcx>,
) -> Option<Vec<(Instance<'tcx>, TypingEnv<'tcx>, bool)>> {
    let trait_def_id = tcx.trait_of_assoc(callee_def_id)?;
    if !is_closed_local_trait(tcx, trait_def_id) {
        return None;
    }

    let impl_count: usize = tcx
        .trait_impls_of(trait_def_id)
        .non_blanket_impls()
        .values()
        .map(Vec::len)
        .sum();

    if impl_count == 0 || impl_count > MAX_LOCAL_CHA_TARGETS {
        return None;
    }

    let mut resolved_targets = Vec::with_capacity(impl_count);

    for (impl_def_id, class) in visible_trait_impls(tcx, trait_def_id) {
        match class {
            ImplClass::OpenBlanket => return None,
            _ if class.forwards(tcx, impl_def_id, callee_def_id) => continue,
            ImplClass::Delegating | ImplClass::Concrete => {}
        }
        match resolve_impl_method(
            tcx,
            impl_def_id,
            callee_def_id,
            callee_args,
            caller_typing_env,
        ) {
            ImplMethod::Resolved(inst, env, is_mono) => {
                if !resolved_targets.iter().any(|(prev, _, _)| *prev == inst) {
                    resolved_targets.push((inst, env, is_mono));
                }
            }
            ImplMethod::Incompatible => {}
            // An unconstrained generic impl (a delegating impl that inherits the method) or one
            // that does not resolve forces the conservative fallback.
            ImplMethod::Unconstrained | ImplMethod::Failed => return None,
        }
    }

    if resolved_targets.is_empty() {
        None
    } else {
        Some(resolved_targets)
    }
}

/// The method of an impl that a trait method call runs.
enum ImplMethod<'tcx> {
    /// The instance of the method, its typing environment, and whether it is monomorphic.
    Resolved(Instance<'tcx>, TypingEnv<'tcx>, bool),
    /// The concrete trait arguments of the impl differ from those of the call.
    Incompatible,
    /// The call does not determine a type or const parameter of the impl.
    Unconstrained,
    /// The instance does not resolve.
    Failed,
}

/// The method that the call of the trait method `callee_def_id` with `callee_args` runs in the
/// impl `impl_def_id`, with the impl's parameters taken from the trait arguments of the call.
fn resolve_impl_method<'tcx>(
    tcx: TyCtxt<'tcx>,
    impl_def_id: DefId,
    callee_def_id: DefId,
    callee_args: GenericArgs<'tcx>,
    caller_typing_env: TypingEnv<'tcx>,
) -> ImplMethod<'tcx> {
    let impl_trait_ref = tcx.impl_trait_ref(impl_def_id).skip_binder();
    let impl_generics = tcx.generics_of(impl_def_id);
    let trait_param_count = tcx.generics_of(impl_trait_ref.def_id).own_params.len();
    let call_trait_args = || {
        callee_args
            .iter()
            .skip(1)
            .take(trait_param_count.saturating_sub(1))
    };

    // Build substitution for `impl_def_id`'s generic params by matching `impl_trait_ref.args[1..]`
    // against the callsite's `callee_args[1..trait_param_count]`.
    let mut param_map: FxHashMap<u32, GenericArg<'tcx>> = FxHashMap::default();
    for (impl_arg, call_arg) in impl_trait_ref.args.iter().skip(1).zip(call_trait_args()) {
        match (impl_arg.kind(), call_arg.kind()) {
            (GenericArgKind::Type(it), _) => {
                if let TyKind::Param(p) = it.kind() {
                    param_map.insert(p.index, call_arg);
                }
            }
            (GenericArgKind::Const(ic), _) => {
                if let ty::ConstKind::Param(p) = ic.kind() {
                    param_map.insert(p.index, call_arg);
                }
            }
            _ => {}
        }
    }

    // Build `impl_args` for every generic parameter of `impl_def_id`: lifetimes are erased, and
    // every other parameter must be determined by `param_map`.
    let mut impl_subst = Vec::with_capacity(impl_generics.own_params.len());
    for param in &impl_generics.own_params {
        match param.kind {
            ty::GenericParamDefKind::Lifetime => {
                impl_subst.push(GenericArg::from(tcx.lifetimes.re_erased));
            }
            ty::GenericParamDefKind::Type { .. } | ty::GenericParamDefKind::Const { .. } => {
                let Some(&mapped) = param_map.get(&param.index) else {
                    return ImplMethod::Unconstrained;
                };
                impl_subst.push(mapped);
            }
        }
    }

    let impl_args_list = tcx.mk_args(&impl_subst);
    // Instantiate once and erase regions; both `self_ty` and the trait args come from the same
    // `instantiated_trait_ref`.
    let instantiated_trait_ref = tcx.erase_and_anonymize_regions(
        ty::EarlyBinder::bind(tcx, impl_trait_ref)
            .instantiate(tcx, impl_args_list)
            .skip_normalization(),
    );
    let instantiated_self = instantiated_trait_ref.self_ty();
    // If `impl_trait_ref` has concrete trait args (e.g. `impl Kind<Core> for Foo`),
    // skip impls whose concrete trait args clearly don't match the callsite's concrete trait args!
    let trait_args_compatible = instantiated_trait_ref
        .args
        .iter()
        .skip(1)
        .zip(call_trait_args())
        .all(|(ia, ca)| match (ia.kind(), ca.kind()) {
            (GenericArgKind::Type(t1), GenericArgKind::Type(t2)) => {
                t1.has_param() || t2.has_param() || t1 == tcx.erase_and_anonymize_regions(t2)
            }
            _ => true,
        });
    if !trait_args_compatible {
        return ImplMethod::Incompatible;
    }

    let new_args = tcx.mk_args_from_iter(
        std::iter::once(GenericArg::from(instantiated_self)).chain(callee_args.iter().skip(1)),
    );
    let (resolve_env, is_mono) = resolve_env(new_args, caller_typing_env);
    match Instance::try_resolve(tcx, resolve_env, callee_def_id, new_args) {
        Ok(Some(inst)) if !matches!(inst.def, InstanceKind::Virtual(_, _)) => {
            ImplMethod::Resolved(inst, resolve_env, is_mono)
        }
        _ => ImplMethod::Failed,
    }
}

/// The impls of a trait that the workspace index closes, as the crate under analysis sees them.
#[derive(Debug)]
pub enum VisibleChaTargets<'tcx> {
    /// The method instance of each impl that the crate sees (its own and those of its
    /// dependencies), and the stable crate ids of the crates of these impls: the cached summaries
    /// of the index stand only for the impls of the other crates.
    Resolved {
        /// The method instances with their typing environments.
        targets: Vec<(Instance<'tcx>, TypingEnv<'tcx>)>,
        /// The stable crate ids of the crates of the impls.
        crates: Vec<u64>,
    },
    /// A visible impl is an open blanket impl, or an impl whose method the call may run lies in a
    /// crate outside the workspace: the trait is not closed.
    Open,
    /// A visible impl does not resolve.
    Unresolved,
}

/// Layer 3B: the method instances that the call of the trait method `callee_def_id` with
/// `callee_args` runs in the impls that the crate under analysis sees, for a trait that the
/// workspace index closes. They join the call graph, so the solver closes a cycle through the
/// trait (`Shared::len -> <dyn Src>::len -> Shared::len`) from below. An impl whose parameters the
/// call determines gives the instance of the caller's arguments; another generic impl gives its
/// polymorphic method (the trait's default method for an inherited one, also for a delegating
/// impl), whose calls through its own parameters the index closes in turn. A delegating impl
/// that overrides the method forwards it and gives none.
#[must_use]
pub fn resolve_visible_cha_targets<'tcx>(
    tcx: TyCtxt<'tcx>,
    callee_def_id: DefId,
    callee_args: GenericArgs<'tcx>,
    caller_typing_env: TypingEnv<'tcx>,
    workspace_crates: &BTreeSet<u64>,
) -> VisibleChaTargets<'tcx> {
    let Some(trait_def_id) = tcx.trait_of_assoc(callee_def_id) else {
        return VisibleChaTargets::Unresolved;
    };
    let mut targets = Vec::new();
    let mut crates = Vec::new();
    for (impl_def_id, class) in visible_trait_impls(tcx, trait_def_id) {
        if class.forwards(tcx, impl_def_id, callee_def_id) {
            continue;
        }
        let impl_crate = tcx.stable_crate_id(impl_def_id.krate).as_u64();
        if class == ImplClass::OpenBlanket
            || (!impl_def_id.is_local() && !workspace_crates.contains(&impl_crate))
        {
            return VisibleChaTargets::Open;
        }
        let target = match resolve_impl_method(
            tcx,
            impl_def_id,
            callee_def_id,
            callee_args,
            caller_typing_env,
        ) {
            ImplMethod::Resolved(inst, env, _) => (inst, env),
            ImplMethod::Incompatible => continue,
            ImplMethod::Unconstrained => polymorphic_method(
                tcx,
                tcx.impl_item_implementor_ids(impl_def_id)
                    .get(&callee_def_id)
                    .copied()
                    .unwrap_or(callee_def_id),
            ),
            ImplMethod::Failed => return VisibleChaTargets::Unresolved,
        };
        if !targets.contains(&target) {
            targets.push(target);
        }
        if !crates.contains(&impl_crate) {
            crates.push(impl_crate);
        }
    }
    VisibleChaTargets::Resolved { targets, crates }
}

/// The polymorphic method `method` with its own parameters, and its typing environment: the
/// method of a generic impl whose parameters a call does not determine, or the default method of
/// a trait for every impl that inherits it.
fn polymorphic_method(tcx: TyCtxt<'_>, method: DefId) -> (Instance<'_>, TypingEnv<'_>) {
    (
        Instance::new_raw(method, GenericArgs::identity_for_item(tcx, method)),
        TypingEnv::non_body_analysis(tcx, method),
    )
}

/// The trait default methods that the local impls of non-stdlib traits inherit, by the key of the
/// trait method and the impl, so they are analyzed and exported into
/// `CrateSummaryCache.trait_impls` for `--closed-world`: the index must hold every implementation
/// of a trait method that it closes.
///
/// A concrete impl gets the instance of its inherited method. A generic impl (a delegating one
/// too: it forwards only the methods it overrides), a method with type parameters of its own, an
/// unsized `Self`, or an instance that does not resolve gets the polymorphic default method of
/// the trait, whose calls through `Self` the index closes in turn and otherwise leave the entry
/// unknown. A method that requires `Self: Sized` does not exist for an unsized concrete `Self`.
/// An open blanket impl keeps the trait open (see `collect_local_trait_impl_summaries`) and gets
/// none.
#[must_use]
pub fn discover_inherited_default_methods(
    tcx: TyCtxt<'_>,
) -> Vec<(String, DefId, Instance<'_>, TypingEnv<'_>)> {
    let mut out = Vec::new();
    for (trait_def_id, impls) in local_trait_impls(tcx) {
        let trait_methods: Vec<_> = tcx
            .associated_items(trait_def_id)
            .in_definition_order()
            .filter(|item| item.is_method() && item.defaultness(tcx).has_value())
            .collect();
        if trait_methods.is_empty() {
            continue;
        }

        for (impl_def_id, class) in impls {
            if class == ImplClass::OpenBlanket {
                continue;
            }
            let impl_trait_ref = tcx.impl_trait_ref(impl_def_id).skip_binder();
            let concrete_args = (!impl_trait_ref.has_non_region_param())
                .then(|| tcx.erase_and_anonymize_regions(impl_trait_ref.args));
            let sized_self = concrete_args.is_some_and(|args| {
                args.type_at(0)
                    .is_sized(tcx, TypingEnv::fully_monomorphized())
            });

            let overridden: FxHashSet<DefId> = tcx
                .associated_items(impl_def_id)
                .in_definition_order()
                .filter_map(ty::AssocItem::trait_item_def_id)
                .collect();

            for tm in &trait_methods {
                if overridden.contains(&tm.def_id) {
                    continue;
                }
                if concrete_args.is_some()
                    && !sized_self
                    && method_requires_sized_self(tcx, tm.def_id)
                {
                    continue;
                }
                let method_gens = tcx.generics_of(tm.def_id);
                let only_lifetimes = method_gens
                    .own_params
                    .iter()
                    .all(|p| matches!(p.kind, ty::GenericParamDefKind::Lifetime));
                let env = TypingEnv::fully_monomorphized();
                let instance = concrete_args
                    .filter(|_| sized_self && only_lifetimes)
                    .and_then(|args| {
                        let full_args = tcx.mk_args_from_iter(
                            args.iter().chain(
                                method_gens
                                    .own_params
                                    .iter()
                                    .map(|_| GenericArg::from(tcx.lifetimes.re_erased)),
                            ),
                        );
                        Instance::try_resolve(tcx, env, tm.def_id, full_args).ok()?
                    })
                    .filter(|inst| !matches!(inst.def, InstanceKind::Virtual(_, _)));
                let (inst, env) = match instance {
                    Some(inst) => (inst, env),
                    None => polymorphic_method(tcx, tm.def_id),
                };
                out.push((canonical_def_key(tcx, tm.def_id), impl_def_id, inst, env));
            }
        }
    }
    out
}

/// Export all local non-stdlib trait-impl method summaries for `CrateSummaryCache.trait_impls`.
#[must_use]
pub fn collect_local_trait_impl_summaries(
    tcx: TyCtxt<'_>,
    local_nodes: &FxHashMap<LocalDefId, NodeId>,
    inherited_default_nodes: &[(String, DefId, NodeId)],
    graph: &CallGraph,
    result: &AnalysisResult,
) -> BTreeMap<String, Vec<TraitImplSummary>> {
    let mut map: BTreeMap<String, Vec<TraitImplSummary>> = BTreeMap::new();
    let impl_crate = tcx.stable_crate_id(LOCAL_CRATE).as_u64();

    for (trait_def_id, impls) in local_trait_impls(tcx) {
        let trait_crate = tcx.stable_crate_id(trait_def_id.krate).as_u64();

        for (impl_def_id, class) in impls {
            match class {
                // It forwards the methods it overrides; `inherited_default_nodes` holds those that
                // it inherits.
                ImplClass::Delegating => continue,
                ImplClass::Concrete => {}
                // Record open blanket impls so `--closed-world` conservatively stays open.
                ImplClass::OpenBlanket => {
                    let impl_key = canonical_def_key(tcx, impl_def_id);
                    let impl_disp = tcx.def_path_str(impl_def_id);
                    for tm in tcx
                        .associated_items(trait_def_id)
                        .in_definition_order()
                        .filter(|i| i.is_fn())
                    {
                        let trait_method_key = canonical_def_key(tcx, tm.def_id);
                        map.entry(trait_method_key)
                            .or_default()
                            .push(TraitImplSummary {
                                impl_cache_key: impl_key.clone(),
                                impl_display_name: impl_disp.clone(),
                                trait_crate,
                                impl_crate,
                                is_non_delegating_blanket: true,
                                summary: CachedFunctionSummary {
                                    display_name: impl_disp.clone(),
                                    def_path: impl_disp.clone(),
                                    effects: EffectSummary::unknown(),
                                    hot_effects: None,
                                    extended_effects: ExtendedEffects::empty(),
                                    witness_frames: Vec::new(),
                                    witness_locations: Vec::new(),
                                    call_edges: 0,
                                    predicate: AbstractPredicate::UnresolvedDynamicDispatch,
                                    incomplete_reason: Some(IncompleteReason::Unresolved),
                                },
                            });
                    }
                    continue;
                }
            }

            // Export overridden methods from this concrete impl
            for assoc in tcx.associated_items(impl_def_id).in_definition_order() {
                if !assoc.is_fn() {
                    continue;
                }
                let Some(trait_item_did) = assoc.trait_item_def_id() else {
                    continue;
                };
                let Some(method_local_id) = assoc.def_id.as_local() else {
                    continue;
                };
                let Some(&node_id) = local_nodes.get(&method_local_id) else {
                    continue;
                };
                let Some(cached) = build_cached_summary(graph, result, node_id) else {
                    continue;
                };
                let trait_method_key = canonical_def_key(tcx, trait_item_did);
                let impl_cache_key = canonical_def_key(tcx, assoc.def_id);
                map.entry(trait_method_key)
                    .or_default()
                    .push(TraitImplSummary {
                        impl_cache_key,
                        impl_display_name: cached.display_name.clone(),
                        trait_crate,
                        impl_crate,
                        is_non_delegating_blanket: false,
                        summary: cached,
                    });
            }
        }
    }

    // Export inherited default method instantiations
    for (trait_method_key, impl_def_id, node_id) in inherited_default_nodes {
        if let Some(cached) = build_cached_summary(graph, result, *node_id) {
            let impl_cache_key = format!(
                "{}::default@{}",
                trait_method_key,
                canonical_def_key(tcx, *impl_def_id)
            );
            let trait_def_id = tcx.impl_trait_ref(*impl_def_id).skip_binder().def_id;
            map.entry(trait_method_key.clone())
                .or_default()
                .push(TraitImplSummary {
                    impl_cache_key,
                    impl_display_name: cached.display_name.clone(),
                    trait_crate: tcx.stable_crate_id(trait_def_id.krate).as_u64(),
                    impl_crate,
                    is_non_delegating_blanket: false,
                    summary: cached,
                });
        }
    }

    map
}

fn method_requires_sized_self(tcx: TyCtxt<'_>, method_def_id: DefId) -> bool {
    tcx.lang_items()
        .sized_trait()
        .is_some_and(|sized_did| has_param_trait_bound(tcx, method_def_id, sized_did, 0))
}

fn build_cached_summary(
    graph: &CallGraph,
    result: &AnalysisResult,
    node_id: NodeId,
) -> Option<CachedFunctionSummary> {
    let node = graph.node(node_id);
    let sum = result.summaries.get(&node_id)?;
    Some(CachedFunctionSummary::from_node_summary(
        node.def_path.clone(),
        sum,
        &result.witnesses,
    ))
}
