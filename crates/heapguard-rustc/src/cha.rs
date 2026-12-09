//! Class Hierarchy Analysis (CHA) for `dyn Trait` devirtualization.
//!
//! Two layers:
//! - **Layer 3A (Automatic, 100% open-world sound):** Resolves `InstanceKind::Virtual` calls
//!   for local traits closed by Rust privacy (private / `pub(crate)` traits, sealed `pub` traits
//!   with a non-exported local supertrait, or any local trait inside a binary crate).
//! - **Layer 3B (Opt-in `--closed-world` workspace CHA):** Exports local trait-impl summaries
//!   into `CrateSummaryCache` and resolves cross-crate `Virtual` calls against a merged
//!   `WorkspaceChaIndex` (excluding open stdlib traits and user `--open-trait` patterns).

use heapguard_analysis::{AnalysisResult, CallGraph, NodeId};
use heapguard_models::{EffectSummary, ExtendedEffects};
use heapguard_report::{CachedFunctionSummary, TraitImplSummary};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def_id::{DefId, LocalDefId};
use rustc_middle::ty::{
    self, GenericArg, GenericArgKind, GenericArgs, Instance, InstanceKind, Ty, TyCtxt, TyKind,
    TypeVisitableExt, TypingEnv,
};
use rustc_span::sym;
use std::collections::BTreeMap;

/// Maximum concrete impls for Layer 3A live-MIR CHA (keeps intra-crate graph bounded).
pub const MAX_LOCAL_CHA_TARGETS: usize = 64;
/// Maximum concrete impls for Layer 3B cached-summary workspace CHA.
pub const MAX_WORKSPACE_CHA_TARGETS: usize = 256;

/// Canonical cache key (`<crate><verbose_def_path>`) invariant across `pub use` re-exports.
#[must_use]
pub fn canonical_def_key(tcx: TyCtxt<'_>, def_id: DefId) -> String {
    let krate = tcx.crate_name(def_id.krate);
    let path = tcx.def_path(def_id).to_string_no_crate_verbose();
    format!("{krate}{path}")
}

/// Returns true if `trait_def_id` is a local trait whose complete set of implementations
/// is guaranteed by Rust's privacy/coherence rules to live in the current crate:
/// 1. Binary crate (`entry_fn().is_some()`), OR
/// 2. The trait itself is not publicly exported (`!effective_visibilities.is_exported`), OR
/// 3. Any supertrait is a local trait that is not publicly exported (sealed-trait pattern).
#[must_use]
pub fn is_closed_local_trait(tcx: TyCtxt<'_>, trait_def_id: DefId) -> bool {
    let Some(local_trait_id) = trait_def_id.as_local() else {
        return false;
    };
    if tcx.entry_fn(()).is_some() {
        return true;
    }
    let vis = tcx.effective_visibilities(());
    if !vis.is_exported(local_trait_id) {
        return true;
    }
    // Check sealed-trait pattern transitively: any reachable local supertrait that is not
    // publicly exported seals the trait against external implementations.
    let mut visited = FxHashSet::default();
    let mut stack = vec![trait_def_id];
    while let Some(cur) = stack.pop() {
        if !visited.insert(cur) {
            continue;
        }
        for (clause, _) in tcx.explicit_super_clauses_of(cur).skip_binder() {
            if let Some(trait_pred) = clause.as_trait_clause() {
                let super_did = trait_pred.skip_binder().def_id();
                if let Some(super_local) = super_did.as_local() {
                    if !vis.is_exported(super_local) {
                        return true;
                    }
                    stack.push(super_did);
                }
            }
        }
    }
    false
}

/// Returns true if `impl_def_id` is a pure delegating blanket impl such as
/// `impl<T: Trait + ?Sized> Trait for &T | &mut T | Box<T> | Arc<T> | Rc<T>`,
/// which only forwards to another concrete `Trait` impl and adds no new receiver types.
#[must_use]
pub fn is_delegating_blanket_impl(
    tcx: TyCtxt<'_>,
    trait_def_id: DefId,
    impl_def_id: DefId,
) -> bool {
    let self_ty = tcx.impl_trait_ref(impl_def_id).skip_binder().self_ty();
    let wrapped_param = unwrap_delegating_wrapper_param(tcx, self_ty);
    let Some(param_idx) = wrapped_param else {
        return false;
    };

    // Verify the impl requires `T: Trait` where `T` is that wrapped parameter.
    for (pred, _) in tcx.clauses_of(impl_def_id).clauses {
        if let Some(trait_pred) = pred.as_trait_clause() {
            let tpred = trait_pred.skip_binder();
            if tpred.def_id() == trait_def_id
                && let TyKind::Param(p) = tpred.self_ty().kind()
                && p.index == param_idx
            {
                return true;
            }
        }
    }
    false
}

fn unwrap_delegating_wrapper_param<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> Option<u32> {
    match ty.kind() {
        TyKind::Ref(_, inner, _) => match inner.kind() {
            TyKind::Param(p) => Some(p.index),
            _ => None,
        },
        TyKind::Adt(adt, args) => {
            let is_smart_ptr = adt.is_box()
                || tcx.is_diagnostic_item(sym::Arc, adt.did())
                || tcx.is_diagnostic_item(sym::Rc, adt.did());
            if is_smart_ptr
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
/// `None` if the trait is open, has a non-delegating blanket impl, has an unconstrained
/// generic impl, exceeds `MAX_LOCAL_CHA_TARGETS`, or any impl fails to resolve cleanly.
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

    let trait_impls = tcx.trait_impls_of(trait_def_id);

    // Soundness guard: bail out if any non-delegating blanket impl exists.
    for &blanket_impl_id in trait_impls.blanket_impls() {
        if !is_delegating_blanket_impl(tcx, trait_def_id, blanket_impl_id) {
            return None;
        }
    }

    let concrete_impl_count: usize = trait_impls.non_blanket_impls().values().map(Vec::len).sum();

    if concrete_impl_count == 0 || concrete_impl_count > MAX_LOCAL_CHA_TARGETS {
        return None;
    }

    let trait_generics = tcx.generics_of(trait_def_id);
    let trait_param_count = trait_generics.own_params.len();

    let mut resolved_targets = Vec::with_capacity(concrete_impl_count);

    for &impl_def_id in trait_impls.non_blanket_impls().values().flatten() {
        // Also skip delegating impls that land in `non_blanket_impls` (e.g. `impl<T: Trait> Trait for &T`
        // or `Box<T>` — rustc indexes `&T` and `Box<T>` under `SimplifiedType::Ref`/`Adt`!).
        if is_delegating_blanket_impl(tcx, trait_def_id, impl_def_id) {
            continue;
        }

        let impl_trait_ref = tcx.impl_trait_ref(impl_def_id).skip_binder();
        let impl_generics = tcx.generics_of(impl_def_id);

        // Build substitution for `impl_def_id`'s generic params by matching `impl_trait_ref.args[1..]`
        // against the callsite's `callee_args[1..trait_param_count]`.
        let mut param_map: FxHashMap<u32, GenericArg<'tcx>> = FxHashMap::default();
        for (impl_arg, call_arg) in impl_trait_ref.args.iter().skip(1).zip(
            callee_args
                .iter()
                .skip(1)
                .take(trait_param_count.saturating_sub(1)),
        ) {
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

        // Build `impl_args` for every generic parameter of `impl_def_id`.
        // Lifetimes are erased; every non-lifetime param must be determined by `param_map`,
        // otherwise this impl has unconstrained generic parameters and we bail out conservatively!
        let mut impl_subst = Vec::with_capacity(impl_generics.own_params.len());
        let mut unconstrained = false;
        for param in &impl_generics.own_params {
            match param.kind {
                ty::GenericParamDefKind::Lifetime => {
                    impl_subst.push(GenericArg::from(tcx.lifetimes.re_erased));
                }
                ty::GenericParamDefKind::Type { .. } | ty::GenericParamDefKind::Const { .. } => {
                    if let Some(&mapped) = param_map.get(&param.index) {
                        impl_subst.push(mapped);
                    } else {
                        unconstrained = true;
                        break;
                    }
                }
            }
        }
        if unconstrained {
            return None;
        }

        let impl_args_list = tcx.mk_args(&impl_subst);
        let instantiated_self = tcx.erase_and_anonymize_regions(
            ty::EarlyBinder::bind(tcx, impl_trait_ref.self_ty())
                .instantiate(tcx, impl_args_list)
                .skip_normalization(),
        );
        // If `impl_trait_ref` has concrete trait args (e.g. `impl Kind<Core> for Foo`),
        // skip impls whose concrete trait args clearly don't match the callsite's concrete trait args!
        let instantiated_trait_ref = tcx.erase_and_anonymize_regions(
            ty::EarlyBinder::bind(tcx, impl_trait_ref)
                .instantiate(tcx, impl_args_list)
                .skip_normalization(),
        );
        let trait_args_compatible = instantiated_trait_ref
            .args
            .iter()
            .skip(1)
            .zip(
                callee_args
                    .iter()
                    .skip(1)
                    .take(trait_param_count.saturating_sub(1)),
            )
            .all(|(ia, ca)| match (ia.kind(), ca.kind()) {
                (GenericArgKind::Type(t1), GenericArgKind::Type(t2)) => {
                    t1.has_param()
                        || t2.has_param()
                        || tcx.erase_and_anonymize_regions(t1)
                            == tcx.erase_and_anonymize_regions(t2)
                }
                _ => true,
            });
        if !trait_args_compatible {
            continue;
        }

        let new_args = tcx.mk_args_from_iter(
            std::iter::once(GenericArg::from(instantiated_self)).chain(callee_args.iter().skip(1)),
        );
        let is_mono = !new_args.has_param() && !new_args.has_escaping_bound_vars();
        let resolve_env = if is_mono {
            TypingEnv::fully_monomorphized()
        } else {
            caller_typing_env
        };

        match Instance::try_resolve(tcx, resolve_env, callee_def_id, new_args) {
            Ok(Some(inst)) if !matches!(inst.def, InstanceKind::Virtual(_, _)) => {
                if !resolved_targets.iter().any(|(prev, _, _)| *prev == inst) {
                    resolved_targets.push((inst, resolve_env, is_mono));
                }
            }
            _ => {
                // Any impl we cannot resolve cleanly forces conservative fallback.
                return None;
            }
        }
    }

    if resolved_targets.is_empty() {
        None
    } else {
        Some(resolved_targets)
    }
}

/// Discover inherited trait default methods on concrete local non-stdlib trait impls so they
/// are analyzed and exported into `CrateSummaryCache.trait_impls` for `--closed-world`.
#[must_use]
pub fn discover_inherited_default_methods(
    tcx: TyCtxt<'_>,
) -> Vec<(String, DefId, Instance<'_>, TypingEnv<'_>)> {
    let mut out = Vec::new();
    for (&trait_def_id, impl_ids) in tcx.all_local_trait_impls(()) {
        let trait_krate = tcx.crate_name(trait_def_id.krate);
        if matches!(trait_krate.as_str(), "core" | "alloc" | "std") {
            continue;
        }
        let trait_methods: Vec<_> = tcx
            .associated_items(trait_def_id)
            .in_definition_order()
            .filter(|item| {
                item.is_method()
                    && item.defaultness(tcx).has_value()
                    && !method_requires_sized_self(tcx, item.def_id)
            })
            .collect();
        if trait_methods.is_empty() {
            continue;
        }

        for &impl_local_id in impl_ids {
            let impl_def_id = impl_local_id.to_def_id();
            let impl_trait_ref = tcx.impl_trait_ref(impl_def_id).skip_binder();
            if matches!(impl_trait_ref.self_ty().kind(), TyKind::Param(_))
                || is_delegating_blanket_impl(tcx, trait_def_id, impl_def_id)
            {
                continue;
            }
            // Only instantiate default methods for impls with no non-region generic params
            // (generic default methods stay safe via trait-level analysis).
            if impl_trait_ref.has_non_region_param() {
                continue;
            }
            let erased_self = tcx.erase_and_anonymize_regions(impl_trait_ref.self_ty());
            if !erased_self.is_sized(tcx, TypingEnv::fully_monomorphized()) {
                continue;
            }

            let overridden: rustc_hash::FxHashSet<DefId> = tcx
                .associated_items(impl_def_id)
                .in_definition_order()
                .filter_map(rustc_middle::ty::AssocItem::trait_item_def_id)
                .collect();

            let erased_args = tcx.erase_and_anonymize_regions(impl_trait_ref.args);
            for tm in &trait_methods {
                if overridden.contains(&tm.def_id) {
                    continue;
                }
                // Skip methods that have their own extra generic params
                let method_gens = tcx.generics_of(tm.def_id);
                if !method_gens
                    .own_params
                    .iter()
                    .all(|p| matches!(p.kind, ty::GenericParamDefKind::Lifetime))
                {
                    continue;
                }
                let full_args = tcx.mk_args_from_iter(
                    erased_args.iter().chain(
                        method_gens
                            .own_params
                            .iter()
                            .map(|_| GenericArg::from(tcx.lifetimes.re_erased)),
                    ),
                );
                let env = TypingEnv::fully_monomorphized();
                if let Ok(Some(inst)) = Instance::try_resolve(tcx, env, tm.def_id, full_args)
                    && !matches!(inst.def, InstanceKind::Virtual(_, _))
                {
                    let trait_method_key = canonical_def_key(tcx, tm.def_id);
                    out.push((trait_method_key, impl_def_id, inst, env));
                }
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

    for (&trait_def_id, impl_ids) in tcx.all_local_trait_impls(()) {
        let trait_krate = tcx.crate_name(trait_def_id.krate);
        if matches!(trait_krate.as_str(), "core" | "alloc" | "std") {
            continue;
        }

        for &impl_local_id in impl_ids {
            let impl_def_id = impl_local_id.to_def_id();
            let impl_trait_ref = tcx.impl_trait_ref(impl_def_id).skip_binder();

            if is_delegating_blanket_impl(tcx, trait_def_id, impl_def_id) {
                continue;
            }

            // Record non-delegating blanket impls so `--closed-world` conservatively stays open.
            if matches!(impl_trait_ref.self_ty().kind(), TyKind::Param(_)) {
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
                            is_non_delegating_blanket: true,
                            summary: CachedFunctionSummary {
                                display_name: impl_disp.clone(),
                                def_path: impl_disp.clone(),
                                effects: EffectSummary::unknown(),
                                hot_effects: None,
                                extended_effects: ExtendedEffects::empty(),
                                witness_frames: Vec::new(),
                                call_edges: 0,
                            },
                        });
                }
                continue;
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
            map.entry(trait_method_key.clone())
                .or_default()
                .push(TraitImplSummary {
                    impl_cache_key,
                    impl_display_name: cached.display_name.clone(),
                    is_non_delegating_blanket: false,
                    summary: cached,
                });
        }
    }

    map
}

fn method_requires_sized_self(tcx: TyCtxt<'_>, method_def_id: DefId) -> bool {
    let Some(sized_did) = tcx.lang_items().sized_trait() else {
        return false;
    };
    for (clause, _) in tcx.clauses_of(method_def_id).clauses {
        if let Some(trait_pred) = clause.as_trait_clause() {
            let tpred = trait_pred.skip_binder();
            if tpred.def_id() == sized_did
                && let TyKind::Param(p) = tpred.self_ty().kind()
                && p.index == 0
            {
                return true;
            }
        }
    }
    false
}

fn build_cached_summary(
    graph: &CallGraph,
    result: &AnalysisResult,
    node_id: NodeId,
) -> Option<CachedFunctionSummary> {
    let node = graph.node(node_id);
    let sum = result.summaries.get(&node_id)?;
    let (witness_frames, call_edges) = match &sum.primary_site {
        Some(site) => {
            let w = result.witnesses.get(site.witness);
            (
                w.frames.iter().map(|f| f.function_name.clone()).collect(),
                site.call_edges,
            )
        }
        None => (Vec::new(), 0),
    };
    Some(CachedFunctionSummary {
        display_name: sum.display_name.clone(),
        def_path: node.def_path.clone(),
        effects: sum.effects,
        hot_effects: Some(sum.hot_effects),
        extended_effects: sum.extended_effects,
        witness_frames,
        call_edges,
    })
}
