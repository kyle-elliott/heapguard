//! The calls that the formatting machinery of `core::fmt` makes for a body, which the walk adds
//! where the body sets them up. `core` makes them inside functions without type arguments, which
//! the walk takes as allocation-free (`Formatter::write_fmt`, `Formatter::write_str`,
//! `Formatter::debug_struct_field2_finish`, `DebugList::entry`):
//!
//! - `format_args!` stores the `fmt` method of the formatting trait of each argument as a function
//!   pointer (`core::fmt::rt::Argument::new_display::<T>`), which the formatting of the
//!   `fmt::Arguments` calls. The reification of that method stands for its call.
//! - A `#[derive(Debug)]` and the debug builders take each field or entry as a `&dyn Debug`, whose
//!   `fmt` the builder calls. The unsizing coercion to a trait object of a formatting trait stands
//!   for the call of that trait's `fmt` on the coerced value.
//! - A `Formatter` writes into its writer, a `&mut dyn fmt::Write`. The body that builds a
//!   formatter over a writer (`ToString::to_string` over its `String`) stands for the writes of
//!   the formatter and of every implementation that formats into it, which therefore stays
//!   allocation-free as long as it only writes to the formatter, also where an optimized body
//!   inlines the methods of the formatter and writes to its writer itself.
//! - `fmt::write`, which `fmt::Write::write_fmt` and `io::Write::write_fmt` call, builds that
//!   formatter over its writer, a `&mut dyn fmt::Write` that the caller coerces from its writer
//!   (the adapter of `io::Write::write_fmt` over the `io::Write`). The call of `fmt::write`
//!   stands for the writes into the type that the caller coerced, and the formatting of its
//!   arguments counts where `format_args!` captures them.

use super::facts::CompanionCall;
use crate::indirect::LocalIndirectFacts;
use crate::rustc_util::{
    assoc_named, instantiate_ty, is_formatter_adt, operand_plain_local, unsized_pointees,
};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::{
    AggregateKind, Body, CastKind, Local, Operand, Place, ProjectionElem, Rvalue, StatementKind,
};
use rustc_middle::ty::adjustment::PointerCoercion;
use rustc_middle::ty::{Instance, TyCtxt, TyKind, TypingEnv};
use rustc_span::{Spanned, Symbol, sym};

/// The methods of `fmt::Write` that a `Formatter` calls on its writer: `write_str` for text and
/// `write_char` for padding.
const FORMATTER_WRITER_METHODS: [&str; 2] = ["write_str", "write_char"];

/// The most locals between the read of the writer of a `Formatter` and the call that takes it
/// that [`is_formatter_writer`] follows, each a copy or a reborrow: an inlined
/// `Formatter::write_fmt` passes a copy of the writer, and a reborrow of it adds one. A longer
/// chain leaves the call to its resolution.
const MAX_WRITER_COPIES: usize = 4;

/// Whether the call of `func` with `args` in `body` writes to the writer of a `Formatter` that
/// the body reads from the formatter: a method of `fmt::Write` or `fmt::write` on it, which an
/// optimized body makes where it inlines `Formatter::write_fmt` or `Formatter::write_str`. Like
/// the methods of the formatter, the call writes to the writer, whose owner pays for the writes
/// ([`deferred_formatting_calls`]), and the arguments of `fmt::write` are counted where
/// `format_args!` captures them.
pub(super) fn writes_formatter_writer<'tcx>(
    tcx: TyCtxt<'tcx>,
    body: &Body<'tcx>,
    func: &Operand<'tcx>,
    args: &[Spanned<Operand<'tcx>>],
) -> bool {
    let Some(&TyKind::FnDef(def_id, _)) = func.constant().map(|c| c.const_.ty().kind()) else {
        return false;
    };
    let writes = match tcx.opt_item_name(def_id).as_ref().map(Symbol::as_str) {
        Some("write") => is_fmt_write(tcx, def_id),
        Some("write_str" | "write_char" | "write_fmt") => tcx
            .trait_of_assoc(def_id)
            .is_some_and(|trait_id| is_core_fmt_item(tcx, trait_id, "Write")),
        _ => false,
    };
    writes
        && args.first().is_some_and(|writer| match &writer.node {
            Operand::Copy(place) | Operand::Move(place) => {
                is_formatter_writer(tcx, body, *place, MAX_WRITER_COPIES)
            }
            _ => false,
        })
}

/// The calls of the writer that the call of `func` with `args` in `body` makes when `func` is
/// `fmt::write`: `write_str` and `write_char` ([`FORMATTER_WRITER_METHODS`]) of each type that
/// `facts` know the writer, a `&mut dyn fmt::Write`, was coerced from, or of the trait object on
/// the writer when they do not. A type parameter stays a trait method of a type parameter, and a
/// trait object a dynamic dispatch, as their calls would be.
pub(super) fn fmt_write_writer_calls<'tcx>(
    tcx: TyCtxt<'tcx>,
    body: &Body<'tcx>,
    facts: &LocalIndirectFacts<'tcx>,
    func: &Operand<'tcx>,
    args: &[Spanned<Operand<'tcx>>],
) -> Option<Vec<CompanionCall<'tcx>>> {
    let &TyKind::FnDef(def_id, _) = func.constant()?.const_.ty().kind() else {
        return None;
    };
    let calls_fmt_write = tcx
        .opt_item_name(def_id)
        .is_some_and(|name| name.as_str() == "write")
        && is_fmt_write(tcx, def_id);
    if !calls_fmt_write {
        return None;
    }
    let writer = &args.first()?.node;
    let TyKind::Ref(_, object_ty, _) = *writer.ty(body, tcx).kind() else {
        return None;
    };
    let TyKind::Dynamic(predicates, ..) = object_ty.kind() else {
        return None;
    };
    let write_trait = predicates.principal_def_id()?;
    let methods = FORMATTER_WRITER_METHODS
        .iter()
        .filter_map(|name| assoc_named(tcx, write_trait, name));
    let writer_tys = operand_plain_local(writer).and_then(|local| facts.get_unsize_set(local));
    let calls = if let Some(writer_tys) = writer_tys {
        writer_tys
            .iter()
            .flat_map(|&writer_ty| {
                let args = tcx.mk_args(&[writer_ty.into()]);
                methods
                    .clone()
                    .map(move |method| CompanionCall::item(method, args, None))
            })
            .collect()
    } else {
        let args = tcx.mk_args(&[object_ty.into()]);
        methods
            .map(|method| CompanionCall::item(method, args, Some(0)))
            .collect()
    };
    Some(calls)
}

/// Whether `place` holds the writer of a `Formatter`: its field, or a local that every
/// assignment sets to a copy or a reborrow of the writer, through at most `copies` locals.
fn is_formatter_writer<'tcx>(
    tcx: TyCtxt<'tcx>,
    body: &Body<'tcx>,
    place: Place<'tcx>,
    copies: usize,
) -> bool {
    match place.as_ref().last_projection() {
        Some((base, ProjectionElem::Field(..))) => matches!(
            base.ty(body, tcx).ty.kind(),
            TyKind::Adt(adt, _) if is_formatter_adt(tcx, adt.did())
        ),
        None => copies > 0 && is_formatter_writer_local(tcx, body, place.local, copies - 1),
        Some(_) => false,
    }
}

/// Whether `local` is assigned, and only to a copy of the writer of a `Formatter` or to a
/// reborrow of a local that holds it ([`is_formatter_writer`]).
fn is_formatter_writer_local<'tcx>(
    tcx: TyCtxt<'tcx>,
    body: &Body<'tcx>,
    local: Local,
    copies: usize,
) -> bool {
    let mut assigned = false;
    for bb_data in body.basic_blocks.iter() {
        for stmt in &bb_data.statements {
            let StatementKind::Assign(assign) = &stmt.kind else {
                continue;
            };
            let (target, rvalue) = &**assign;
            if target.local != local {
                continue;
            }
            let holds_writer = target.projection.is_empty()
                && match rvalue {
                    Rvalue::Use(Operand::Copy(source) | Operand::Move(source), _) => {
                        is_formatter_writer(tcx, body, *source, copies)
                    }
                    Rvalue::Ref(_, _, source) => {
                        matches!(source.as_ref().last_projection(), Some((base, ProjectionElem::Deref))
                            if base.projection.is_empty()
                                && copies > 0
                                && is_formatter_writer_local(tcx, body, base.local, copies - 1))
                    }
                    _ => false,
                };
            if !holds_writer {
                return false;
            }
            assigned = true;
        }
    }
    assigned
}

/// The calls that `rvalue` of `body`, the body of `instance`, sets up for `core::fmt`, with the
/// operand that they take as receiver: the `fmt` method of a formatting trait that a
/// reification stores for a `format_args!` argument or that the vtable of a coercion to a
/// formatting trait object holds, or the methods of the writer of a `Formatter` that the
/// aggregate builds.
pub(super) fn deferred_formatting_calls<'a, 'tcx>(
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &Body<'tcx>,
    rvalue: &'a Rvalue<'tcx>,
) -> Option<(Vec<CompanionCall<'tcx>>, Option<&'a Operand<'tcx>>)> {
    match rvalue {
        Rvalue::Cast(
            CastKind::PointerCoercion(PointerCoercion::ReifyFnPointer(_), _),
            fn_item,
            _,
        ) => {
            let raw_ty = fn_item.ty(body, tcx);
            let fn_ty = instantiate_ty(tcx, instance, typing_env, raw_ty).unwrap_or(raw_ty);
            let TyKind::FnDef(def_id, args) = *fn_ty.kind() else {
                return None;
            };
            let is_formatting_method = tcx.opt_item_name(def_id) == Some(sym::fmt)
                && tcx
                    .trait_of_assoc(def_id)
                    .is_some_and(|trait_id| is_formatting_trait(tcx, trait_id));
            is_formatting_method.then(|| {
                let call = CompanionCall::item(def_id, args.skip_binder(), None);
                (vec![call], None)
            })
        }
        Rvalue::Cast(CastKind::PointerCoercion(PointerCoercion::Unsize, _), value, target) => {
            let (self_ty, object_ty) = unsized_pointees(value.ty(body, tcx), *target)?;
            let TyKind::Dynamic(predicates, ..) = object_ty.kind() else {
                return None;
            };
            let trait_id = predicates.principal_def_id()?;
            if !is_formatting_trait(tcx, trait_id) {
                return None;
            }
            let fmt = assoc_named(tcx, trait_id, sym::fmt.as_str())?;
            let self_ty = instantiate_ty(tcx, instance, typing_env, self_ty).unwrap_or(self_ty);
            // An upcast of a trait object calls through its vtable: the value is the receiver
            // that devirtualizes the call.
            let upcast = matches!(self_ty.kind(), TyKind::Dynamic(..));
            let args = tcx.mk_args(&[self_ty.into()]);
            let call = CompanionCall::item(fmt, args, upcast.then_some(0));
            Some((vec![call], upcast.then_some(value)))
        }
        Rvalue::Aggregate(kind, fields) => {
            let AggregateKind::Adt(adt_did, ..) = **kind else {
                return None;
            };
            if !is_formatter_adt(tcx, adt_did) {
                return None;
            }
            fields.iter().find_map(|field| {
                let TyKind::Ref(_, writer_ty, _) = *field.ty(body, tcx).kind() else {
                    return None;
                };
                let TyKind::Dynamic(predicates, ..) = writer_ty.kind() else {
                    return None;
                };
                let write_trait = predicates.principal_def_id()?;
                let args = tcx.mk_args(&[writer_ty.into()]);
                let calls = FORMATTER_WRITER_METHODS
                    .iter()
                    .filter_map(|name| assoc_named(tcx, write_trait, name))
                    .map(|method| CompanionCall::item(method, args, Some(0)))
                    .collect();
                Some((calls, Some(field)))
            })
        }
        _ => None,
    }
}

/// Whether `trait_id` is a formatting trait of `core::fmt` (`Display`, `Debug`, `LowerHex`, ...):
/// a trait of that module with a `fmt` method, which `fmt::Write` lacks.
fn is_formatting_trait(tcx: TyCtxt<'_>, trait_id: DefId) -> bool {
    is_in_core_fmt(tcx, trait_id) && assoc_named(tcx, trait_id, sym::fmt.as_str()).is_some()
}

/// Whether `def_id`, an item named `write`, is the function `core::fmt::write`.
fn is_fmt_write(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    matches!(tcx.def_kind(def_id), DefKind::Fn) && is_in_core_fmt(tcx, def_id)
}

/// Whether `def_id` is the item `name` of `core::fmt`.
fn is_core_fmt_item(tcx: TyCtxt<'_>, def_id: DefId, name: &str) -> bool {
    tcx.opt_item_name(def_id)
        .is_some_and(|item| item.as_str() == name)
        && is_in_core_fmt(tcx, def_id)
}

/// Whether `def_id` is an item of the module `core::fmt`.
fn is_in_core_fmt(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    tcx.crate_name(def_id.krate) == sym::core
        && tcx
            .opt_parent(def_id)
            .and_then(|module| tcx.opt_item_name(module))
            == Some(sym::fmt)
}
