//! The signature guard of the purity rules: no rule that calls a function pure (a list, a module
//! rule, a rule of `core`, a panic helper) may describe one whose signature takes a callback,
//! whose body runs code of the caller that the rule does not see.

use rustc_hir::def::DefKind;
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{self, CallerBoundsIterator, ParamEnv, Ty, TyCtxt, TyKind};

/// The depth to which [`takes_callback`] walks the type of an input, in nested types: a callback
/// deeper in an input is too unusual to pay the walk for. Six, as the purity of the type
/// arguments of a function of `core` walks.
const MAX_GUARD_DEPTH: usize = 6;

/// Whether the signature of `def_id` takes a callback: an input (polymorphic, so a parameter
/// counts by its bounds) that is or holds, behind references, pointers, slices, arrays, tuples
/// and the arguments of ADTs and aliases, a function pointer, a function item, a closure or a
/// coroutine, a trait object of an `Fn*` or `AsyncFn*` trait, or a type parameter that a trait
/// clause of the function's environment bounds by one.
pub(crate) fn takes_callback(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    if !matches!(tcx.def_kind(def_id), DefKind::Fn | DefKind::AssocFn) {
        return false;
    }
    let sig = tcx.fn_sig(def_id).instantiate_identity().skip_binder();
    let env = tcx.param_env(def_id);
    sig.inputs()
        .iter()
        .any(|&input| holds_callback(tcx, env, input, 0))
}

/// Whether `ty` is or holds a callback ([`takes_callback`]) at nesting `depth`.
fn holds_callback<'tcx>(
    tcx: TyCtxt<'tcx>,
    env: ParamEnv<'tcx>,
    ty: Ty<'tcx>,
    depth: usize,
) -> bool {
    if depth > MAX_GUARD_DEPTH {
        return false;
    }
    let nested = |ty| holds_callback(tcx, env, ty, depth + 1);
    match ty.kind() {
        TyKind::FnPtr(..)
        | TyKind::FnDef(..)
        | TyKind::Closure(..)
        | TyKind::Coroutine(..)
        | TyKind::CoroutineClosure(..) => true,
        TyKind::Dynamic(predicates, ..) => predicates
            .principal_def_id()
            .is_some_and(|principal| is_fn_trait(tcx, principal)),
        TyKind::Param(_) => env.caller_bounds().trait_clauses(tcx).iter().any(|clause| {
            let clause = clause.skip_binder();
            clause.self_ty() == ty && is_fn_trait(tcx, clause.def_id())
        }),
        TyKind::Ref(_, inner, _)
        | TyKind::RawPtr(inner, _)
        | TyKind::Slice(inner)
        | TyKind::Array(inner, _) => nested(*inner),
        TyKind::Tuple(fields) => fields.iter().any(nested),
        TyKind::Adt(_, args) | TyKind::Alias(_, ty::AliasTy { args, .. }) => {
            args.types().any(nested)
        }
        _ => false,
    }
}

/// Whether `trait_def_id` is `Fn`, `FnMut`, `FnOnce` or one of their `async` forms.
fn is_fn_trait(tcx: TyCtxt<'_>, trait_def_id: DefId) -> bool {
    tcx.fn_trait_kind_from_def_id(trait_def_id).is_some()
        || tcx.async_fn_trait_kind_from_def_id(trait_def_id).is_some()
}
