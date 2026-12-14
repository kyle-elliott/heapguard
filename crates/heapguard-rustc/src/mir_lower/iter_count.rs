//! The standard iterator methods that the lowering counts: the calls of `Iterator::next`, and how
//! the items of the result of a method relate to the count of its receiver. One classification,
//! by the crate and the name of the callee, serves the trip counts of loops and the symbolic
//! counts.

use crate::rustc_util::{call_fn_def_id, is_stdlib_crate};
use rustc_hir::def_id::DefId;
use rustc_middle::mir::Operand;
use rustc_middle::ty::TyCtxt;
use rustc_span::sym;

/// How the items that the result of a standard method yields relate to the count of its
/// receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum IterCount {
    /// As many: the iterator of a collection, or an adapter that keeps each item (`iter`, `rev`,
    /// `map`).
    Same,
    /// At most as many: an adapter that may drop items (`filter`, `zip`, `step_by`), or the
    /// characters of the bytes of a string.
    AtMost,
    /// At most as many, and at most the second argument (`take`).
    Take,
    /// As many less the second argument (`skip`).
    Skip,
}

/// How the method `callee` of the standard library counts the items of its result; `None` for
/// any other function.
pub(super) fn iter_count(tcx: TyCtxt<'_>, callee: DefId) -> Option<IterCount> {
    if !is_stdlib_crate(tcx, callee) {
        return None;
    }
    Some(match tcx.item_name(callee).as_str() {
        "into_iter" | "iter" | "iter_mut" | "keys" | "values" | "bytes" | "rev" | "enumerate"
        | "copied" | "cloned" | "fuse" | "peekable" | "map" | "inspect" => IterCount::Same,
        "filter" | "filter_map" | "zip" | "step_by" | "take_while" | "skip_while" | "map_while"
        | "chars" | "char_indices" => IterCount::AtMost,
        "take" => IterCount::Take,
        "skip" => IterCount::Skip,
        _ => return None,
    })
}

/// Whether `func` is `Iterator::next` of the standard library. A `next` of the user's code may
/// yield any number of items from an iterator of the standard library.
pub(super) fn is_iterator_next<'tcx>(tcx: TyCtxt<'tcx>, func: &Operand<'tcx>) -> bool {
    call_fn_def_id(func)
        .is_some_and(|did| is_stdlib_crate(tcx, did) && tcx.item_name(did) == sym::next)
}
