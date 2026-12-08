//! The facts of the in-place collect of the standard library: a `collect` into a `Vec` from
//! in-place adapters over a `vec::IntoIter`, which may write the items into the buffer of the
//! source (`alloc::vec::in_place_collect`).
//!
//! The trait system decides which iterators qualify: an iterator is in place when it implements
//! the private `InPlaceCollect` of `alloc`, and its `InPlaceIterable` constants give the steps.

use super::facts::safe_layout_of;
use heapguard_models::{ElementLayout, InPlaceCollect};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{CrateNum, DefId};
use rustc_middle::mir::UnevaluatedConst;
use rustc_middle::ty::{Instance, IsRigid, Ty, TyCtxt, TyKind, TypingEnv, Unnormalized};
use rustc_span::{DUMMY_SP, sym};

/// The items of the standard library that decide an in-place collect.
#[derive(Debug)]
pub(super) struct InPlaceItems {
    /// `IntoIterator::IntoIter`: the iterator of the input of `from_iter`.
    into_iter: DefId,
    /// `InPlaceCollect::Src`: the element of the `vec::IntoIter` under an in-place iterator.
    src: DefId,
    /// `InPlaceIterable::MERGE_BY`.
    merge_by: DefId,
    /// `InPlaceIterable::EXPAND_BY`.
    expand_by: DefId,
}

impl InPlaceItems {
    /// The items, or `None` when the standard library has not all of them.
    pub(super) fn find(tcx: TyCtxt<'_>) -> Option<Self> {
        let into_iterator = tcx.get_diagnostic_item(sym::IntoIterator)?;
        let alloc = tcx.get_diagnostic_item(sym::Vec)?.krate;
        let in_place_collect = trait_named(tcx, alloc, "InPlaceCollect")?;
        let in_place_iterable = trait_named(tcx, into_iterator.krate, "InPlaceIterable")?;
        Some(Self {
            into_iter: assoc_named(tcx, into_iterator, "IntoIter")?,
            src: assoc_named(tcx, in_place_collect, "Src")?,
            merge_by: assoc_named(tcx, in_place_iterable, "MERGE_BY")?,
            expand_by: assoc_named(tcx, in_place_iterable, "EXPAND_BY")?,
        })
    }

    /// The facts of the call of `instance`, a `collect` into a `Vec` ([`is_vec_collect`]), when
    /// the standard library collects its iterator in place.
    pub(super) fn facts<'tcx>(
        &self,
        tcx: TyCtxt<'tcx>,
        typing_env: TypingEnv<'tcx>,
        instance: Instance<'tcx>,
    ) -> Option<InPlaceCollect> {
        let sig = tcx.instantiate_bound_regions_with_erased(
            tcx.fn_sig(instance.def_id())
                .instantiate(tcx, instance.args)
                .skip_normalization(),
        );
        let [input] = sig.inputs() else {
            return None;
        };
        let TyKind::Adt(vec, vec_args) = sig.output().kind() else {
            return None;
        };
        if !tcx.is_diagnostic_item(sym::Vec, vec.did()) {
            return None;
        }
        let iter = normalize(tcx, typing_env, projection(tcx, self.into_iter, *input))?;
        let source = normalize(tcx, typing_env, projection(tcx, self.src, iter))?;
        Some(InPlaceCollect {
            source: element_layout(tcx, typing_env, source)?,
            dest: element_layout(tcx, typing_env, vec_args.type_at(0))?,
            merge_by: Some(step(tcx, typing_env, self.merge_by, iter)?).filter(|&n| n != 0),
            expand_by: Some(step(tcx, typing_env, self.expand_by, iter)?).filter(|&n| n != 0),
        })
    }
}

/// `Iterator::collect` or `FromIterator::from_iter` of an implementation: the callees whose
/// result may be a `Vec` that std collects in place.
pub(super) fn is_vec_collect(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    tcx.is_diagnostic_item(sym::iterator_collect_fn, def_id)
        || (tcx.def_kind(def_id) == DefKind::AssocFn
            && tcx
                .associated_item(def_id)
                .trait_item_def_id()
                .and_then(|item| tcx.trait_of_assoc(item))
                .is_some_and(|tr| tcx.is_diagnostic_item(sym::FromIterator, tr)))
}

/// The associated type `item` of `self_ty`, to normalize.
fn projection<'tcx>(tcx: TyCtxt<'tcx>, item: DefId, self_ty: Ty<'tcx>) -> Ty<'tcx> {
    Ty::new_projection(tcx, IsRigid::No, item, [self_ty])
}

/// The trait of `krate` named `name`; private traits too.
fn trait_named(tcx: TyCtxt<'_>, krate: CrateNum, name: &str) -> Option<DefId> {
    tcx.traits(krate)
        .iter()
        .copied()
        .find(|&def_id| tcx.item_name(def_id).as_str() == name)
}

/// The associated item of `trait_def_id` named `name`.
fn assoc_named(tcx: TyCtxt<'_>, trait_def_id: DefId, name: &str) -> Option<DefId> {
    tcx.associated_item_def_ids(trait_def_id)
        .iter()
        .copied()
        .find(|&def_id| tcx.item_name(def_id).as_str() == name)
}

/// `ty` normalized, or `None` when no implementation gives the projection.
fn normalize<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Option<Ty<'tcx>> {
    tcx.try_normalize_erasing_regions(typing_env, Unnormalized::new(ty))
        .ok()
        .filter(|normalized| !matches!(normalized.kind(), TyKind::Alias(..)))
}

/// The layout of a sized element type.
fn element_layout<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Option<ElementLayout> {
    let layout = safe_layout_of(tcx, typing_env, ty).filter(|layout| layout.is_sized())?;
    Some(ElementLayout {
        size: layout.size.bytes(),
        align: layout.align.bytes(),
    })
}

/// The word of the `Option<NonZero<usize>>` step constant `item` of `iter`, zero for `None`
/// (the niche of `NonZero`), or `None` when it does not evaluate.
fn step<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    item: DefId,
    iter: Ty<'tcx>,
) -> Option<u64> {
    let constant = UnevaluatedConst::new(item, tcx.mk_args(&[iter.into()]));
    let value = tcx
        .const_eval_resolve(typing_env, constant, DUMMY_SP)
        .ok()?;
    Some(value.try_to_scalar_int()?.to_target_usize(tcx))
}
