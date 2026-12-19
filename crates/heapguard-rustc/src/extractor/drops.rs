//! The destructors that the drop of a value runs: the `Drop` impls of the types that the value
//! owns, without the values that a guard, a borrow or a weak reference only points to. And the
//! type parameters that a caller knows to need no drop, which a walk of a polymorphic body under
//! the caller's typing environment relies on.

use crate::rustc_util::assoc_named;
use rustc_hash::FxHashSet;
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{
    self, GenericArg, GenericArgs, Instance, List, Ty, TyCtxt, TyKind, TypeVisitableExt, TypingEnv,
};

/// The types of `core`, `alloc` and `std` whose drop never drops a value of their type
/// parameters: the lock guards, which release the lock (`std::sync` and `std::sync::nonpoison`),
/// the borrows of a `RefCell`, the `BinaryHeap` borrow `PeekMut`, which restores the heap order,
/// a `Weak` reference, which frees only the allocation of a value that the last `Arc` or `Rc`
/// has dropped, and `MaybeUninit`. `ManuallyDrop`, `PhantomData` and references are told by
/// their kind.
const NON_OWNING_STD_ADTS: [&str; 12] = [
    "MutexGuard",
    "MappedMutexGuard",
    "RwLockReadGuard",
    "RwLockWriteGuard",
    "MappedRwLockReadGuard",
    "MappedRwLockWriteGuard",
    "ReentrantLockGuard",
    "Ref",
    "RefMut",
    "PeekMut",
    "Weak",
    "MaybeUninit",
];

/// The type parameters and projections in the arguments of `instance` that `typing_env` proves
/// need no drop (`T: Copy`) while the declaration of `instance` does not. A walk of the
/// polymorphic body of `instance` under `typing_env` drops a value of them as nothing, so its
/// node must not stand for the call of a caller that lacks these facts.
///
/// The declaration knows such a type to need no drop only as the argument of a type parameter of
/// its own whose bounds rule the drop out, which its own environment decides: its bounds
/// instantiated with the caller's arguments need not normalize without the caller's bounds (the
/// trait solver overflows on `<impl Override as Override>::Behavior` under
/// `<impl Override as Override>::Behavior: Behavior` beside `impl<B: Behavior> Override for B`).
/// A type nested in an argument (`T` in `Vec<T>`) is not known to need no drop.
pub(super) fn caller_drop_free_params<'tcx>(
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
) -> &'tcx List<Ty<'tcx>> {
    if !instance.args.has_non_region_param() {
        return List::empty();
    }
    let def_id = instance.def_id();
    let declared_params = GenericArgs::identity_for_item(tcx, def_id);
    let mut drop_free = Vec::new();
    let mut declared_env = None;
    for leaf in instance
        .args
        .iter()
        .flat_map(GenericArg::walk)
        .filter_map(GenericArg::as_type)
    {
        if !matches!(leaf.kind(), TyKind::Param(_) | TyKind::Alias(..))
            || !leaf.has_param()
            || leaf.has_escaping_bound_vars()
            || drop_free.contains(&leaf)
            || leaf.needs_drop(tcx, typing_env)
        {
            continue;
        }
        let declared = *declared_env
            .get_or_insert_with(|| TypingEnv::new(tcx.param_env(def_id), typing_env.typing_mode()));
        let declared_drop_free = instance
            .args
            .iter()
            .zip(declared_params)
            .any(|(arg, param)| {
                arg.as_type() == Some(leaf)
                    && param
                        .as_type()
                        .is_some_and(|param| !param.needs_drop(tcx, declared))
            });
        if !declared_drop_free {
            drop_free.push(leaf);
        }
    }
    tcx.mk_type_list(&drop_free)
}

/// The destructors that the drop of a value runs.
#[derive(Default)]
pub(super) struct DropDestructors<'tcx> {
    /// The non-stdlib `Drop::drop` destructors, each as `(drop_fn_def_id, drop_args, definite)`,
    /// where `definite` is true when the destructor is guaranteed to run whenever the value is
    /// dropped (not behind an enum, collection, or shared pointer).
    pub(super) custom: Vec<(DefId, GenericArgs<'tcx>, bool)>,
    /// The first type parameter (or projection of one) that needs a drop among the values that
    /// the value owns, with whether some of them is dropped whenever the value is: its destructor
    /// is known only in an instance.
    pub(super) type_param: Option<(Ty<'tcx>, bool)>,
}

/// Collects the destructors reachable when a value of `ty` is dropped: the non-stdlib
/// `Drop::drop` impls, and the type parameters whose destructors only an instance knows.
pub(super) fn collect_custom_destructors<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> DropDestructors<'tcx> {
    if !ty.needs_drop(tcx, typing_env) {
        return DropDestructors::default();
    }
    let drop_method = tcx
        .lang_items()
        .drop_trait()
        .and_then(|drop_trait| assoc_named(tcx, drop_trait, "drop"));
    let Some(drop_method) = drop_method else {
        return DropDestructors::default();
    };
    let mut visited = None;
    let mut out = DropDestructors::default();
    collect_custom_destructors_rec(
        tcx,
        typing_env,
        drop_method,
        ty,
        true,
        0,
        &mut visited,
        &mut out,
    );
    out
}

#[expect(
    clippy::too_many_arguments,
    reason = "recursive walk threads tcx, env, cached drop_method, depth, visited set, and output vec"
)]
fn collect_custom_destructors_rec<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    drop_method: DefId,
    ty: Ty<'tcx>,
    definite: bool,
    depth: usize,
    visited: &mut Option<FxHashSet<Ty<'tcx>>>,
    out: &mut DropDestructors<'tcx>,
) {
    if depth > 16 || (depth > 0 && !ty.needs_drop(tcx, typing_env)) {
        return;
    }
    if depth > 0 && !visited.get_or_insert_with(FxHashSet::default).insert(ty) {
        return;
    }
    match ty.kind() {
        TyKind::Adt(adt, args) => {
            let in_std = crate::rustc_util::is_stdlib_crate(tcx, adt.did());
            if adt.is_manually_drop()
                || adt.is_phantom_data()
                || (in_std
                    && tcx
                        .opt_item_name(adt.did())
                        .is_some_and(|n| NON_OWNING_STD_ADTS.contains(&n.as_str())))
            {
                return;
            }
            if let Some(dtor) = adt.destructor(tcx)
                && !crate::rustc_util::is_stdlib_crate(tcx, dtor.did)
            {
                let drop_args = tcx.mk_args(&[ty::GenericArg::from(ty)]);
                out.custom.push((drop_method, drop_args, definite));
            }
            if adt.is_union() {
                return;
            }
            if in_std {
                // The other stdlib wrappers (`Box`, `Option`, `Result`, `Vec`, `Arc`, `Mutex`,
                // ...) drop values of their generic type parameters; avoid walking private
                // raw-pointer fields. Only a `Box` drops its value whenever it is dropped: an
                // enum or a collection may hold none, and an `Arc` or `Rc` drops it only as the
                // last reference.
                let child_definite = definite && adt.is_box();
                for inner_ty in args.types() {
                    collect_custom_destructors_rec(
                        tcx,
                        typing_env,
                        drop_method,
                        inner_ty,
                        child_definite,
                        depth + 1,
                        visited,
                        out,
                    );
                }
            } else {
                let child_definite = definite && adt.is_struct();
                for field in adt.all_fields() {
                    let raw_fty = field.ty(tcx, *args);
                    let fty = tcx
                        .try_normalize_erasing_regions(typing_env, raw_fty)
                        .unwrap_or_else(|_| raw_fty.skip_normalization());
                    collect_custom_destructors_rec(
                        tcx,
                        typing_env,
                        drop_method,
                        fty,
                        child_definite,
                        depth + 1,
                        visited,
                        out,
                    );
                }
            }
        }
        TyKind::Tuple(elems) => {
            for elem in *elems {
                collect_custom_destructors_rec(
                    tcx,
                    typing_env,
                    drop_method,
                    elem,
                    definite,
                    depth + 1,
                    visited,
                    out,
                );
            }
        }
        TyKind::Array(elem, _) | TyKind::Slice(elem) => {
            collect_custom_destructors_rec(
                tcx,
                typing_env,
                drop_method,
                *elem,
                false,
                depth + 1,
                visited,
                out,
            );
        }
        TyKind::Closure(_, args) => {
            collect_custom_destructors_rec(
                tcx,
                typing_env,
                drop_method,
                args.as_closure().tupled_upvars_ty(),
                definite,
                depth + 1,
                visited,
                out,
            );
        }
        // A type parameter that may need a drop: the drop glue of an instance runs its
        // destructor.
        TyKind::Param(_) | TyKind::Alias(..) if ty.has_non_region_param() => {
            let leaf = out.type_param.get_or_insert((ty, definite));
            leaf.1 |= definite;
        }
        _ => {}
    }
}
