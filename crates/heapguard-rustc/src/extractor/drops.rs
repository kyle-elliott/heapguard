//! The destructors that the drop of a value runs: the `Drop` impls of the types that the value
//! owns, without the values that a guard, a borrow or a weak reference only points to, the
//! destructors of its type parameters, which are conditions of the caller, and the deallocation of
//! its heap memory ([`MirExtractor::drop_targets`]).

use super::MirExtractor;
use super::facts::is_heap_owning_drop_ty;
use super::resolve::{CallSite, Resolved};
use crate::identity::NameSource;
use crate::identity::ids;
use crate::rustc_util::assoc_named;
use heapguard_analysis::{CallTarget, FrameName, LocalEffectFact, WitnessFrame};
use heapguard_models::{
    AbstractPredicate, AbstractSize, AllocationKind, EffectSummary, ExtendedEffects, HeapEffects,
};
use rustc_hash::FxHashSet;
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{self, GenericArgs, Ty, TyCtxt, TyKind, TypeVisitableExt, TypingEnv};
use smallvec::SmallVec;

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

/// The destructors that the drop of a value runs.
#[derive(Default)]
pub(super) struct DropDestructors<'tcx> {
    /// The non-stdlib `Drop::drop` destructors, each as `(drop_fn_def_id, drop_args, definite)`,
    /// where `definite` is true when the destructor is guaranteed to run whenever the value is
    /// dropped (not behind an enum, collection, or shared pointer).
    pub(super) custom: Vec<(DefId, GenericArgs<'tcx>, bool)>,
    /// Each type parameter (or projection of one) that needs a drop among the values that the
    /// value owns, with whether some value of it is dropped whenever the value is: its destructor
    /// is known only in an instance.
    pub(super) type_params: SmallVec<[(Ty<'tcx>, bool); 1]>,
}

/// A call that the drop of a value makes.
pub(super) struct DropTarget<'tcx> {
    /// The callee.
    pub(super) resolved: Resolved<'tcx>,
    /// The call runs whenever the value is dropped.
    pub(super) definite: bool,
    /// The call is the drop glue that frees the heap memory of the value (a drop edge, which
    /// `--include-drops` decides on).
    pub(super) glue: bool,
}

impl<'tcx> MirExtractor<'_, 'tcx> {
    /// The calls that the drop of a value of `ty` at `site` makes, in this order: the `Drop`
    /// impls of the types that it owns outside the standard library, the destructor of each type
    /// parameter that it owns (a condition of the caller), and with `include_drops` the drop
    /// glue that frees its heap memory. A call that the graph leaves out has no name.
    pub(super) fn drop_targets(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        ty: Ty<'tcx>,
    ) -> SmallVec<[DropTarget<'tcx>; 2]> {
        let mut targets = SmallVec::new();
        let DropDestructors {
            custom,
            type_params,
        } = collect_custom_destructors(self.tcx, site.typing_env, ty);
        for (dtor_def_id, dtor_args, definite) in custom {
            targets.push(DropTarget {
                resolved: self.resolve_fn_def(site, dtor_def_id, dtor_args),
                definite,
                glue: false,
            });
        }
        for (param_ty, definite) in type_params {
            targets.push(DropTarget {
                resolved: self.condition_of_drop(param_ty),
                definite,
                glue: false,
            });
        }
        if self.include_drops
            && ty.needs_drop(self.tcx, site.typing_env)
            && is_heap_owning_drop_ty(self.tcx, site.typing_env, ty)
        {
            targets.push(DropTarget {
                resolved: self.drop_glue_call(ty),
                definite: true,
                glue: true,
            });
        }
        targets
    }

    /// The call of the drop glue of `ty`, which owns heap memory: a node that deallocates.
    fn drop_glue_call(&mut self, ty: Ty<'tcx>) -> Resolved<'tcx> {
        let id = ids::drop_glue(self.tcx, ty);
        let drop_node = if let Some(node) = self.graph.node_of(id) {
            node
        } else {
            let name = self.intern(NameSource::DropInPlace(ty));
            self.graph.get_or_insert_node(id, name, None, false)
        };
        let drop_name = self.intern(NameSource::DropOf(ty));
        if !self.graph.node(drop_node).is_model_derived {
            let deallocate = FrameName::Fn(self.graph.names.intern_static("allocator::deallocate"));
            let node = self.graph.node_mut(drop_node);
            node.is_model_derived = true;
            node.local_effects = EffectSummary::definite(HeapEffects::DEALLOCATE);
            node.local_fact = Some(LocalEffectFact {
                kind: AllocationKind::Deallocation,
                size: AbstractSize::Unknown,
                predicate: AbstractPredicate::Always,
                head_span: None,
                witness_tail: vec![WitnessFrame::named(deallocate)],
            });
        }
        Resolved::new(
            CallTarget::Direct(drop_node),
            Some(drop_name),
            ExtendedEffects::empty(),
        )
    }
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
            match out.type_params.iter_mut().find(|(param, _)| *param == ty) {
                Some(leaf) => leaf.1 |= definite,
                None => out.type_params.push((ty, definite)),
            }
        }
        _ => {}
    }
}
