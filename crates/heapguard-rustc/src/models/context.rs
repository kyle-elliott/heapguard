//! The facts of a call that a semantic model reads ([`CallTypeContext`]), built only for a call
//! that a model describes and only as far as the model needs them
//! ([`SemanticModel::context_needs`]).

use crate::extractor::safe_layout_of;
use crate::identity::CanonicalPrinter;
use crate::rustc_util::{instantiated_fn_sig, is_alloc_or_std_crate, is_core_or_std_crate};
use heapguard_models::{
    CallTypeContext, CollectTarget, ContextNeeds, InPlaceCollect, SemanticModel,
};
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{Instance, Ty, TyCtxt, TyKind, TypingEnv};
use rustc_span::sym;

/// The facts of the call of `instance` under `typing_env` that `model` reads; `in_place` gives the
/// facts of a `collect` in place when the model reads them.
pub(crate) fn call_type_context<'tcx>(
    tcx: TyCtxt<'tcx>,
    printer: &CanonicalPrinter<'tcx>,
    typing_env: TypingEnv<'tcx>,
    instance: Instance<'tcx>,
    model: SemanticModel,
    in_place: impl FnOnce() -> Option<InPlaceCollect>,
) -> CallTypeContext {
    let needs = model.context_needs();
    let mut ctx = CallTypeContext::default();
    if needs.contains(ContextNeeds::IN_PLACE) {
        ctx.in_place_collect = in_place();
    }
    if needs.contains(ContextNeeds::BUFFER_MOVE) {
        ctx.zero_alloc_buffer_move = is_zero_alloc_string_from(tcx, instance);
    }
    if needs.contains(ContextNeeds::HASHER) {
        ctx.builds_random_state = builds_random_state(tcx, instance);
    }
    // `Iterator::collect::<B>`: the target `B`, and for a `Vec` the layout of its element.
    if needs.contains(ContextNeeds::COLLECT_TARGET)
        && tcx.is_diagnostic_item(sym::iterator_collect_fn, instance.def_id())
        && let Some(target) = instance.args.types().nth(1)
    {
        match target.kind() {
            TyKind::Adt(adt, adt_args) if tcx.is_diagnostic_item(sym::Vec, adt.did()) => {
                ctx.collect_target = Some(CollectTarget::Vec);
                if let Some(elem) = adt_args.types().next() {
                    populate_elem_layout(tcx, printer, typing_env, elem, &mut ctx);
                }
                return ctx;
            }
            TyKind::Adt(adt, _) if is_string_adt(tcx, adt.did()) => {
                ctx.collect_target = Some(CollectTarget::String);
            }
            TyKind::Adt(adt, _) if tcx.is_diagnostic_item(sym::HashMap, adt.did()) => {
                ctx.collect_target = Some(CollectTarget::HashMap);
            }
            _ => ctx.collect_target = Some(CollectTarget::Unmodeled),
        }
    }
    // `Cow<B>::to_mut` and `into_owned`: a borrowed type without a model has its `to_owned`
    // walked; a slice gives the layout of its element.
    if needs.contains(ContextNeeds::COW_BORROWED)
        && let Some(borrowed) = instance.args.types().next()
    {
        match borrowed.kind() {
            TyKind::Str => {}
            TyKind::Slice(elem) => {
                populate_elem_layout(tcx, printer, typing_env, *elem, &mut ctx);
                return ctx;
            }
            TyKind::Adt(adt, _)
                if is_core_or_std_crate(tcx, adt.did())
                    && tcx
                        .opt_item_name(adt.did())
                        .is_some_and(|n| matches!(n.as_str(), "Path" | "OsStr" | "CStr")) => {}
            _ => ctx.cow_borrowed_is_unmodeled = true,
        }
    }
    if needs.contains(ContextNeeds::ELEM_LAYOUT)
        && let Some(first) = instance.args.types().next()
    {
        populate_elem_layout(tcx, printer, typing_env, first, &mut ctx);
    }
    ctx
}

/// The size of `elem_ty` into `ctx`, or its name when the size is unknown.
fn populate_elem_layout<'tcx>(
    tcx: TyCtxt<'tcx>,
    printer: &CanonicalPrinter<'tcx>,
    typing_env: TypingEnv<'tcx>,
    elem_ty: Ty<'tcx>,
    ctx: &mut CallTypeContext,
) {
    if let Some(layout) = safe_layout_of(tcx, typing_env, elem_ty)
        && layout.is_sized()
    {
        ctx.elem_size = Some(layout.size.bytes());
    } else {
        // `elem_type_name` is only formatted for symbolic sizes when the byte size is unknown.
        let mut name = String::new();
        printer.write_ty(elem_ty, &mut name);
        ctx.elem_type_name = Some(name);
    }
}

/// Whether `instance` returns a `HashMap` or a `HashSet` whose hasher is a `RandomState` that it
/// takes from no argument: one that it builds (`new`, `default`, `from_iter`, `collect`), not one
/// that the caller passes (`with_hasher`).
fn builds_random_state<'tcx>(tcx: TyCtxt<'tcx>, instance: Instance<'tcx>) -> bool {
    let sig = instantiated_fn_sig(tcx, instance);
    let TyKind::Adt(table, table_args) = sig.output().kind() else {
        return false;
    };
    let hasher_index = if tcx.is_diagnostic_item(sym::HashMap, table.did()) {
        2
    } else if tcx.is_diagnostic_item(sym::HashSet, table.did()) {
        1
    } else {
        return false;
    };
    let Some(hasher) = table_args.types().nth(hasher_index) else {
        return false;
    };
    let TyKind::Adt(hasher_adt, _) = hasher.kind() else {
        return false;
    };
    tcx.crate_name(hasher_adt.did().krate) == sym::std
        && tcx.item_name(hasher_adt.did()).as_str() == "RandomState"
        && !sig.inputs().contains(&hasher)
}

/// Whether `adt_did` is `String`.
fn is_string_adt(tcx: TyCtxt<'_>, adt_did: DefId) -> bool {
    if tcx.is_diagnostic_item(sym::String, adt_did) {
        return true;
    }
    is_alloc_or_std_crate(tcx, adt_did) && tcx.opt_item_name(adt_did) == Some(sym::String)
}

/// Whether `instance` is `<String as From<Box<str>>>::from` or `<String as From<String>>::from`,
/// which moves ownership of an existing buffer without allocating.
fn is_zero_alloc_string_from<'tcx>(tcx: TyCtxt<'tcx>, instance: Instance<'tcx>) -> bool {
    let def_id = instance.def_id();
    if tcx.opt_item_name(def_id) != Some(sym::from) {
        return false;
    }
    let sig = instantiated_fn_sig(tcx, instance);
    let TyKind::Adt(out_adt, _) = sig.output().kind() else {
        return false;
    };
    if !is_string_adt(tcx, out_adt.did()) {
        return false;
    }
    let [src_ty] = sig.inputs() else {
        return false;
    };
    match src_ty.kind() {
        TyKind::Adt(src_adt, _) if is_string_adt(tcx, src_adt.did()) => true,
        TyKind::Adt(src_adt, src_args) if src_adt.is_box() => src_args
            .types()
            .next()
            .is_some_and(|inner| matches!(inner.kind(), TyKind::Str)),
        _ => false,
    }
}
