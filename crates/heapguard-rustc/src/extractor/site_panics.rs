//! The panics that a call of a pure function of `core` decides by its arguments, which the
//! function's model cannot tell: an atomic operation with an ordering that it rejects
//! (`load(Release)`), and the index of a slice or a string by a range (`&s[a..b]`), which panics
//! out of bounds or off a char boundary. The lint `invalid_atomic_ordering` rejects a constant
//! ordering that panics, so a constant ordering decides at the call and another one may panic.
//! The index by a `usize` is a bounds check of the MIR, which is no call, and the full range
//! `..` cannot fail.

use crate::rustc_util::{instantiate_ty, is_alloc_or_std_crate};
use rustc_attr_ir::LangItem;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::{self, AggregateKind, Body, Operand, Rvalue, StatementKind};
use rustc_middle::ty::{self, AdtDef, Instance, Ty, TyCtxt, TyKind, TypingEnv};
use rustc_span::{Spanned, Symbol, sym};

/// The atomic operations that panic on an ordering, by name, with the orderings of their last
/// `Ordering` argument that panic: the ordering of a load or a store, of the failed exchange of
/// `compare_exchange` and `fetch_update`, of a fence.
const PANICKING_ORDERINGS: [(&str, &[&str]); 9] = [
    ("load", &["Release", "AcqRel"]),
    ("store", &["Acquire", "AcqRel"]),
    ("compare_exchange", &["Release", "AcqRel"]),
    ("compare_exchange_weak", &["Release", "AcqRel"]),
    ("fetch_update", &["Release", "AcqRel"]),
    ("try_update", &["Release", "AcqRel"]),
    ("update", &["Release", "AcqRel"]),
    ("fence", &["Relaxed"]),
    ("compiler_fence", &["Relaxed"]),
];

/// Whether the call of `func` with `args` in `body` of `caller` under `typing_env` may panic by
/// its arguments: an atomic operation whose ordering is not a constant that it accepts, or the
/// index of a slice or a string by a range.
pub(super) fn call_site_panics<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    caller: Instance<'tcx>,
    body: &Body<'tcx>,
    func: &Operand<'tcx>,
    args: &[Spanned<Operand<'tcx>>],
) -> bool {
    let TyKind::FnDef(def_id, fn_args) = *func.ty(body, tcx).kind() else {
        return false;
    };
    if tcx.crate_name(def_id.krate) != sym::core {
        return false;
    }
    ordering_panics(tcx, typing_env, body, def_id, args)
        || range_index_panics(tcx, typing_env, caller, def_id, fn_args.skip_binder())
}

/// Whether `def_id` is an atomic operation whose ordering argument of `args` may be one that it
/// rejects.
fn ordering_panics<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &Body<'tcx>,
    def_id: DefId,
    args: &[Spanned<Operand<'tcx>>],
) -> bool {
    if !in_atomic_module(tcx, def_id) {
        return false;
    }
    let Some(name) = tcx.opt_item_name(def_id) else {
        return false;
    };
    let Some((_, panicking)) = PANICKING_ORDERINGS
        .iter()
        .find(|(op, _)| *op == name.as_str())
    else {
        return false;
    };
    let Some((order, adt)) = args.iter().rev().find_map(|arg| {
        let ty = arg.node.ty(body, tcx);
        is_atomic_ordering(tcx, ty).then_some(())?;
        let TyKind::Adt(adt, _) = ty.kind() else {
            return None;
        };
        Some((&arg.node, *adt))
    }) else {
        return false;
    };
    ordering_variant(tcx, typing_env, body, order, adt)
        .is_none_or(|variant| panicking.contains(&variant.as_str()))
}

/// Whether a module `sync::atomic` holds `def_id`.
fn in_atomic_module(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    tcx.def_path(def_id).data.windows(2).any(|pair| {
        pair[0].data.get_opt_name() == Some(sym::sync)
            && pair[1].data.get_opt_name() == Some(sym::atomic)
    })
}

/// Whether `ty` is `core::sync::atomic::Ordering`.
fn is_atomic_ordering(tcx: TyCtxt<'_>, ty: Ty<'_>) -> bool {
    matches!(ty.kind(), TyKind::Adt(adt, _)
        if tcx.item_name(adt.did()) == sym::Ordering && in_atomic_module(tcx, adt.did()))
}

/// The variant of the ordering `op` of type `adt`: a constant, or a local that one statement
/// sets to a constant or to the variant. `None` when the walk cannot tell.
fn ordering_variant<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &Body<'tcx>,
    op: &Operand<'tcx>,
    adt: AdtDef<'tcx>,
) -> Option<Symbol> {
    let local = match op {
        Operand::Constant(constant) => {
            return constant_variant(tcx, typing_env, constant.const_, adt);
        }
        Operand::Copy(place) | Operand::Move(place) if place.projection.is_empty() => place.local,
        _ => return None,
    };
    let mut assigned = body
        .basic_blocks
        .iter()
        .flat_map(|data| &data.statements)
        .filter_map(|stmt| match &stmt.kind {
            StatementKind::Assign(assign) if assign.0.local == local => Some(&assign.1),
            _ => None,
        });
    let (Some(rvalue), None) = (assigned.next(), assigned.next()) else {
        return None;
    };
    match rvalue {
        Rvalue::Use(Operand::Constant(constant), _) => {
            constant_variant(tcx, typing_env, constant.const_, adt)
        }
        Rvalue::Aggregate(kind, fields) if fields.is_empty() => match **kind {
            AggregateKind::Adt(did, variant, ..) if did == adt.did() => {
                Some(adt.variant(variant).name)
            }
            _ => None,
        },
        _ => None,
    }
}

/// The variant of `adt` that the constant `value` holds, by its discriminant.
fn constant_variant<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    value: mir::Const<'tcx>,
    adt: AdtDef<'tcx>,
) -> Option<Symbol> {
    let scalar = value.try_eval_scalar_int(tcx, typing_env)?;
    let bits = scalar.to_bits(scalar.size());
    let (variant, _) = adt
        .discriminants(tcx)
        .find(|(_, discr)| discr.val == bits)?;
    Some(adt.variant(variant).name)
}

/// Whether `def_id` with `fn_args` is the `index` or `index_mut` of a slice, an array, a string, a
/// `Vec` or a `String` by an index other than a `usize` or the full range `..`: a range, which
/// may be out of bounds or off a char boundary.
fn range_index_panics<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    caller: Instance<'tcx>,
    def_id: DefId,
    fn_args: ty::GenericArgs<'tcx>,
) -> bool {
    let Some(trait_id) = tcx.trait_of_assoc(def_id) else {
        return false;
    };
    if !tcx.is_lang_item(trait_id, LangItem::Index)
        && !tcx.is_lang_item(trait_id, LangItem::IndexMut)
    {
        return false;
    }
    let mut types = fn_args
        .types()
        .map(|ty| instantiate_ty(tcx, caller, typing_env, ty).unwrap_or(ty));
    let (Some(indexed), Some(index)) = (types.next(), types.next()) else {
        return false;
    };
    let indexes_buffer = match indexed.kind() {
        TyKind::Slice(_) | TyKind::Array(..) | TyKind::Str => true,
        TyKind::Adt(adt, _) => {
            tcx.is_diagnostic_item(sym::Vec, adt.did())
                || (is_alloc_or_std_crate(tcx, adt.did())
                    && tcx.item_name(adt.did()) == sym::String)
        }
        _ => false,
    };
    if !indexes_buffer {
        return false;
    }
    match index.kind() {
        TyKind::Uint(ty::UintTy::Usize) => false,
        TyKind::Adt(adt, _) => !tcx.is_lang_item(adt.did(), LangItem::RangeFull),
        _ => true,
    }
}
