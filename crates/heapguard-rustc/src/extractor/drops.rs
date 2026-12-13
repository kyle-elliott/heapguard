//! The destructors that the drop of a value runs: the `Drop` impls of the types that the value
//! owns, without the values that a guard, a borrow or a weak reference only points to.

use crate::rustc_util::assoc_named;
use rustc_hash::FxHashSet;
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{self, GenericArgs, Ty, TyCtxt, TyKind, TypingEnv};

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

/// Collects non-stdlib `Drop::drop` destructors reachable when a value of `ty` is dropped.
///
/// Each entry is `(drop_fn_def_id, drop_args, definite)`, where `definite` is true when the
/// destructor is guaranteed to run whenever `ty` is dropped (not behind an enum, collection,
/// or shared pointer).
pub(super) fn collect_custom_destructors<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Vec<(DefId, GenericArgs<'tcx>, bool)> {
    if !ty.needs_drop(tcx, typing_env) {
        return Vec::new();
    }
    let drop_method = tcx
        .lang_items()
        .drop_trait()
        .and_then(|drop_trait| assoc_named(tcx, drop_trait, "drop"));
    let Some(drop_method) = drop_method else {
        return Vec::new();
    };
    let mut visited = None;
    let mut out = Vec::new();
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
    out: &mut Vec<(DefId, GenericArgs<'tcx>, bool)>,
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
                out.push((drop_method, drop_args, definite));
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
        _ => {}
    }
}
