//! The run-local identities of items and of the nodes of the call graph
//! ([`heapguard_analysis::ItemId`], [`heapguard_analysis::InstanceId`]): the definition path hash of
//! an item, and a stable hash of what tells a node apart (the item and its erased arguments, the
//! type parameters that a caller knows to need no drop, the 1-CFA specialization, the dropped
//! type, the impl of the closed-world index). The hash is that of `TyCtxt::type_id_hash`, so it is
//! the same in every crate of a run.

use crate::indirect::ParamSpec;
use crate::rustc_util::is_definition_up_to_regions;
use heapguard_analysis::{InstanceId, ItemId};
use rustc_data_structures::stable_hash::{StableHash, StableHasher};
use rustc_hashes::Hash128;
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{Instance, List, Ty, TyCtxt};
use std::hash::Hasher;

/// The family of the id of an instance with its arguments ([`instance_id`]).
const TAG_INSTANCE: u8 = 0;
/// The family of the id of a node under the type parameters that need no drop
/// ([`with_drop_free`]).
const TAG_DROP_FREE: u8 = 1;
/// The family of the id of a 1-CFA specialization ([`specialized`]).
const TAG_SPECIALIZED: u8 = 2;
/// The family of the id of the drop glue of a type ([`drop_glue`]).
const TAG_DROP_GLUE: u8 = 3;
/// The family of the id of an impl of the closed-world index ([`cha`]).
const TAG_CHA: u8 = 4;
/// The family of the id of an inherited default method ([`inherited`]).
const TAG_INHERITED: u8 = 5;
/// The kind of a parameter that a `dyn Trait` of a known type specializes.
const SPEC_UNSIZE: u8 = 0;
/// The kind of a parameter that a closed set of functions specializes.
const SPEC_FNS: u8 = 1;

/// The `ItemId` of `def_id`.
pub(crate) fn item_id(tcx: TyCtxt<'_>, def_id: DefId) -> ItemId {
    let hash = tcx.def_path_hash(def_id);
    ItemId([hash.stable_crate_id().as_u64(), hash.local_hash().as_u64()])
}

/// The id of the node of `instance`: [`InstanceId::of_item`] for a definition (an instance whose
/// arguments are those of its item up to regions), else a hash of the item and the erased
/// arguments. The kind of the instance stays out, so a shim shares the node of its item.
pub(crate) fn instance_id<'tcx>(tcx: TyCtxt<'tcx>, instance: Instance<'tcx>) -> InstanceId {
    let def_id = instance.def_id();
    let item = item_id(tcx, def_id);
    if is_definition_up_to_regions(tcx, def_id, instance.args) {
        return InstanceId::of_item(item);
    }
    let args = tcx.erase_and_anonymize_regions(instance.args);
    let mut hasher = StableHasher::new();
    hasher.write_u8(TAG_INSTANCE);
    write_halves(&mut hasher, item.0);
    tcx.with_stable_hashing_context(|mut hcx| {
        hcx.while_hashing_spans(false, |hcx| args.stable_hash(hcx, &mut hasher));
    });
    finish(hasher)
}

/// `id` under the type parameters `drop_free` that its caller knows to need no drop; `id` when
/// there are none.
pub(crate) fn with_drop_free<'tcx>(
    tcx: TyCtxt<'tcx>,
    id: InstanceId,
    drop_free: &'tcx List<Ty<'tcx>>,
) -> InstanceId {
    if drop_free.is_empty() {
        return id;
    }
    let drop_free = tcx.erase_and_anonymize_regions(drop_free);
    let mut hasher = StableHasher::new();
    hasher.write_u8(TAG_DROP_FREE);
    write_halves(&mut hasher, id.0);
    tcx.with_stable_hashing_context(|mut hcx| {
        hcx.while_hashing_spans(false, |hcx| drop_free.stable_hash(hcx, &mut hasher));
    });
    finish(hasher)
}

/// The 1-CFA specialization of `base` (after [`with_drop_free`]) by `spec`: for each parameter its
/// index and, for a `dyn Trait` of a known type, that type, for a closed set of functions, their
/// ids in one order, so one set reached in two orders keeps one node.
pub(crate) fn specialized<'tcx>(
    tcx: TyCtxt<'tcx>,
    base: InstanceId,
    spec: &[(usize, ParamSpec<'tcx>)],
) -> InstanceId {
    let mut hasher = StableHasher::new();
    hasher.write_u8(TAG_SPECIALIZED);
    write_halves(&mut hasher, base.0);
    for (index, param) in spec {
        hasher.write_u64(*index as u64);
        match param {
            ParamSpec::UnsizeConcrete(ty) => {
                hasher.write_u8(SPEC_UNSIZE);
                let ty = tcx.erase_and_anonymize_regions(*ty);
                tcx.with_stable_hashing_context(|mut hcx| {
                    hcx.while_hashing_spans(false, |hcx| ty.stable_hash(hcx, &mut hasher));
                });
            }
            ParamSpec::ConstFns(fns) => {
                hasher.write_u8(SPEC_FNS);
                let mut ids: Vec<InstanceId> =
                    fns.iter().map(|&inst| instance_id(tcx, inst)).collect();
                ids.sort_unstable();
                ids.dedup();
                hasher.write_u64(ids.len() as u64);
                for id in ids {
                    write_halves(&mut hasher, id.0);
                }
            }
        }
    }
    finish(hasher)
}

/// The node of the drop glue of `ty`.
pub(crate) fn drop_glue<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> InstanceId {
    let ty = tcx.erase_and_anonymize_regions(ty);
    let mut hasher = StableHasher::new();
    hasher.write_u8(TAG_DROP_GLUE);
    tcx.with_stable_hashing_context(|mut hcx| {
        hcx.while_hashing_spans(false, |hcx| ty.stable_hash(hcx, &mut hasher));
    });
    finish(hasher)
}

/// The node of the impl method `method` of another crate that the closed-world index closes a
/// call over, which only its cached summary describes.
pub(crate) fn cha(method: InstanceId) -> InstanceId {
    let mut hasher = StableHasher::new();
    hasher.write_u8(TAG_CHA);
    write_halves(&mut hasher, method.0);
    finish(hasher)
}

/// The method of the default `trait_method` that the impl `impl_block` inherits.
pub(crate) fn inherited(tcx: TyCtxt<'_>, trait_method: DefId, impl_block: DefId) -> InstanceId {
    let mut hasher = StableHasher::new();
    hasher.write_u8(TAG_INHERITED);
    write_halves(&mut hasher, item_id(tcx, trait_method).0);
    write_halves(&mut hasher, item_id(tcx, impl_block).0);
    finish(hasher)
}

/// Feeds the two halves of an id to `hasher`.
fn write_halves(hasher: &mut StableHasher, halves: [u64; 2]) {
    hasher.write_u64(halves[0]);
    hasher.write_u64(halves[1]);
}

/// The id that `hasher` holds.
fn finish(hasher: StableHasher) -> InstanceId {
    let hash: Hash128 = hasher.finish();
    let value = hash.as_u128();
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the two halves of the 128-bit hash"
    )]
    InstanceId([(value >> 64) as u64, value as u64])
}
