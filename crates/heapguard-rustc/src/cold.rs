//! Cold call sites: calls that run only on the way to a panic or to returning `Err`.
//!
//! A hot-path gate (`--ignore-cold`) is about the allocations of the path that succeeds; the
//! `format!` of an error message, the `Box` of an error value or the formatting before a panic run
//! only when the function fails. A call is cold when every normal path from it ends in a diverging
//! call (a panic, an abort, `process::exit`) or returns with the return place last written as
//! `Result::Err` (`return Err(..)`, the `?` operator's `FromResidual::from_residual`).

use rustc_attr_ir::LangItem;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::{
    self, AggregateKind, BasicBlock, Body, Operand, Place, Rvalue, StatementKind, TerminatorKind,
};
use rustc_middle::ty::{TyCtxt, TyKind};
use rustc_span::{Symbol, sym};

/// What every normal path from a program point does before the function exits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Exit {
    /// Some path returns a success or a value the point does not determine.
    Hot,
    /// Every path diverges or returns the value currently held in `local` (followed back across
    /// temporary moves such as `_tmp = Result::Err(..); drop(..); _0 = move _tmp; return`).
    PendingReturn(mir::Local),
    /// Every path diverges or returns `Err`.
    Cold,
}

impl Exit {
    /// Greatest lower bound across control-flow branches: a point is cold only if every normal
    /// path from it is cold.
    fn meet(self, other: Self) -> Self {
        match (self, other) {
            (Self::Cold, x) | (x, Self::Cold) => x,
            (Self::PendingReturn(a), Self::PendingReturn(b)) if a == b => Self::PendingReturn(a),
            _ => Self::Hot,
        }
    }
}

/// The blocks whose terminator is a cold call, by block index.
#[must_use]
pub fn cold_call_blocks<'tcx>(tcx: TyCtxt<'tcx>, body: &Body<'tcx>) -> Vec<bool> {
    let blocks = &body.basic_blocks;
    // The greatest fixed point: a loop whose only exits are cold is cold.
    let mut entry = vec![Exit::Cold; blocks.len()];
    let mut changed = true;
    while changed {
        changed = false;
        for (bb, data) in blocks.iter_enumerated().rev() {
            if data.is_cleanup {
                continue;
            }
            let mut state = before_terminator(tcx, body, &data.terminator.kind, &entry);
            for stmt in data.statements.iter().rev() {
                state = before_statement(tcx, body, &stmt.kind, state);
            }
            let next = entry[bb.as_usize()].meet(state);
            if next != entry[bb.as_usize()] {
                entry[bb.as_usize()] = next;
                changed = true;
            }
        }
    }

    blocks
        .iter()
        .map(|data| {
            !data.is_cleanup
                && matches!(data.terminator.kind, TerminatorKind::Call { .. })
                && before_terminator(tcx, body, &data.terminator.kind, &entry) == Exit::Cold
        })
        .collect()
}

/// The exit state before `kind` runs, from the entry states of its normal successors.
fn before_terminator<'tcx>(
    tcx: TyCtxt<'tcx>,
    body: &Body<'tcx>,
    kind: &TerminatorKind<'tcx>,
    entry: &[Exit],
) -> Exit {
    let at = |bb: &BasicBlock| entry[bb.as_usize()];
    match kind {
        TerminatorKind::Return => Exit::PendingReturn(mir::RETURN_PLACE),
        TerminatorKind::Unreachable
        | TerminatorKind::UnwindResume
        | TerminatorKind::UnwindTerminate(_) => Exit::Cold,
        TerminatorKind::Goto { target, .. }
        | TerminatorKind::Drop { target, .. }
        | TerminatorKind::Assert { target, .. } => at(target),
        TerminatorKind::FalseEdge { real_target, .. }
        | TerminatorKind::FalseUnwind { real_target, .. } => at(real_target),
        TerminatorKind::SwitchInt { targets, .. } => targets
            .all_targets()
            .iter()
            .map(at)
            .fold(Exit::Cold, Exit::meet),
        TerminatorKind::Call {
            func,
            destination,
            target,
            ..
        } => {
            // A call that never returns (a panic) ends the path.
            let Some(target) = target else {
                return Exit::Cold;
            };
            let after = at(target);
            if let Exit::PendingReturn(watched) = after
                && is_local_place(destination, watched)
            {
                // `?` returns the residual: the error of the callee, converted.
                return if is_from_residual(tcx, body, func) {
                    Exit::Cold
                } else {
                    Exit::Hot
                };
            }
            after
        }
        TerminatorKind::InlineAsm { targets, .. } => {
            targets.iter().map(at).fold(Exit::Cold, Exit::meet)
        }
        TerminatorKind::TailCall { .. }
        | TerminatorKind::Yield { .. }
        | TerminatorKind::CoroutineDrop => Exit::Hot,
    }
}

fn before_statement<'tcx>(
    tcx: TyCtxt<'tcx>,
    body: &Body<'tcx>,
    kind: &StatementKind<'tcx>,
    after: Exit,
) -> Exit {
    let Exit::PendingReturn(watched) = after else {
        return after;
    };
    match kind {
        StatementKind::Assign(assign) if assign.0.local == watched => {
            let (place, rvalue) = &**assign;
            if !place.projection.is_empty() {
                // A field of the watched value; the discriminant written after it decides.
                return after;
            }
            match rvalue {
                Rvalue::Use(Operand::Copy(src) | Operand::Move(src), _)
                    if src.projection.is_empty() =>
                {
                    Exit::PendingReturn(src.local)
                }
                Rvalue::Aggregate(aggregate, _) => match **aggregate {
                    AggregateKind::Adt(adt, variant, ..)
                        if is_result_err(tcx, adt, tcx.adt_def(adt).variant(variant).name) =>
                    {
                        Exit::Cold
                    }
                    _ => Exit::Hot,
                },
                _ => Exit::Hot,
            }
        }
        StatementKind::SetDiscriminant {
            place,
            variant_index,
        } if is_local_place(place, watched) => match body.local_decls[watched].ty.kind() {
            TyKind::Adt(adt, _)
                if is_result_err(tcx, adt.did(), adt.variant(*variant_index).name) =>
            {
                Exit::Cold
            }
            _ => Exit::Hot,
        },
        _ => after,
    }
}

fn is_local_place(place: &Place<'_>, local: mir::Local) -> bool {
    place.local == local && place.projection.is_empty()
}

fn is_result_err(tcx: TyCtxt<'_>, adt: DefId, variant: Symbol) -> bool {
    variant == sym::Err && tcx.is_diagnostic_item(sym::Result, adt)
}

fn is_from_residual<'tcx>(tcx: TyCtxt<'tcx>, body: &Body<'tcx>, func: &Operand<'tcx>) -> bool {
    match func.ty(body, tcx).kind() {
        TyKind::FnDef(def_id, _) => tcx.is_lang_item(*def_id, LangItem::TryTraitFromResidual),
        _ => false,
    }
}
