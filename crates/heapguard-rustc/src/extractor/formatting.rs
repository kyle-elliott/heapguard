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
//!   allocation-free as long as it only writes to the formatter.

use super::facts::CompanionCall;
use crate::rustc_util::{assoc_named, instantiate_ty, is_formatter_adt, unsized_pointees};
use rustc_hir::def_id::DefId;
use rustc_middle::mir::{AggregateKind, Body, CastKind, Operand, Rvalue};
use rustc_middle::ty::adjustment::PointerCoercion;
use rustc_middle::ty::{Instance, TyCtxt, TyKind, TypingEnv};
use rustc_span::sym;

/// The methods of `fmt::Write` that a `Formatter` calls on its writer: `write_str` for text and
/// `write_char` for padding.
const FORMATTER_WRITER_METHODS: [&str; 2] = ["write_str", "write_char"];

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
    tcx.crate_name(trait_id.krate) == sym::core
        && tcx
            .opt_parent(trait_id)
            .and_then(|module| tcx.opt_item_name(module))
            == Some(sym::fmt)
        && assoc_named(tcx, trait_id, sym::fmt.as_str()).is_some()
}
