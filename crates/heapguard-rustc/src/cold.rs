//! Cold call sites: calls that run only on the way to a panic, an abort or returning `Err`.
//!
//! A hot-path gate (`--ignore-cold`) is about the allocations of the path that succeeds; the
//! `format!` of an error message, the `Box` of an error value or the formatting before a panic run
//! only when the function fails. A call is cold when every normal path from it ends in a diverging
//! call (a panic, an abort, `process::exit`, `handle_alloc_error`) or returns with the return place
//! last written as `Result::Err` (`return Err(..)`, the `?` operator's
//! `FromResidual::from_residual`, the `TryReserveError` of a failed allocation), also inside
//! `Poll::Ready(..)`: the error completion of a hand-written `Future::poll` or of an async body,
//! whose return place the coroutine transform wraps in `Poll::Ready`. That holds in every crate,
//! the standard library and the dependencies included.
//!
//! The crates of the workspace can mark more paths cold: in their bodies a call that only a
//! `core::hint::cold_path()` reaches is cold, and so is a call of one of their `#[cold]` functions
//! (`MirExtractor::honors_cold_hints`). The hints of the dependencies and of the standard library
//! are not: they weigh branches for the optimizer, not failures. hashbrown's `#[cold]`
//! `reserve_rehash` grows every hash table, and `likely(len <= 20)` in the stable sort sends every
//! slice longer than 20 elements to the branch that allocates the sort's buffer, both on the path
//! that succeeds.

use crate::rustc_util::{SysrootCrate, normal_predecessors};
use heapguard_analysis::{CallGraph, NodeId};
use rustc_attr_ir::LangItem;
use rustc_hash::FxHashMap;
use rustc_hir::def_id::{DefId, LocalDefId};
use rustc_middle::mir::{
    self, AggregateKind, BasicBlock, Body, Operand, Place, Rvalue, StatementKind, TerminatorKind,
};
use rustc_middle::ty::{self, TyCtxt, TyKind};
use rustc_span::{Symbol, sym};

/// How many calls reach a local closure, and how many of them are not cold.
#[derive(Clone, Copy, Default)]
struct ClosureCalls {
    calls: u32,
    hot: u32,
}

/// Marks each call of a local closure cold when every call into the closure is cold: the closure
/// runs only on the way to a panic or an `Err` return (the closure of `map_err` or `ok_or_else`),
/// so its own effects are cold too. A closure that only such closures call follows. Closures
/// without a resolved call and coroutines (async bodies) keep their calls: they may run from a
/// caller that the graph does not see.
///
/// One pass over the edges and one over the calls of each cold closure.
pub(crate) fn mark_cold_only_closures(
    tcx: TyCtxt<'_>,
    graph: &mut CallGraph,
    local_nodes: &FxHashMap<LocalDefId, NodeId>,
) {
    let mut closures: FxHashMap<NodeId, ClosureCalls> = local_nodes
        .iter()
        .filter(|&(&def_id, _)| {
            tcx.is_closure_like(def_id.to_def_id()) && !tcx.is_coroutine(def_id.to_def_id())
        })
        .map(|(_, &node)| (node, ClosureCalls::default()))
        .collect();
    if closures.is_empty() {
        return;
    }
    for edge in graph.edges() {
        for target in edge.callee.targets() {
            if let Some(calls) = closures.get_mut(target) {
                calls.calls += 1;
                calls.hot += u32::from(!edge.is_cold);
            }
        }
    }
    let mut cold: Vec<NodeId> = closures
        .iter()
        .filter(|(_, calls)| calls.calls > 0 && calls.hot == 0)
        .map(|(&node, _)| node)
        .collect();
    while let Some(closure) = cold.pop() {
        for index in 0..graph.outgoing_edges(closure).len() {
            let edge_id = graph.outgoing_edges(closure)[index];
            let edge = graph.edge_mut(edge_id);
            if edge.is_cold {
                continue;
            }
            edge.is_cold = true;
            for target in edge.callee.targets() {
                if let Some(calls) = closures.get_mut(target) {
                    calls.hot -= 1;
                    if calls.hot == 0 {
                        cold.push(*target);
                    }
                }
            }
        }
    }
}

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

/// The blocks whose terminator is a cold call, by block index; with `cold_hints`, the branches
/// that a `core::hint::cold_path()` of the body marks are cold too.
#[must_use]
pub fn cold_call_blocks<'tcx>(tcx: TyCtxt<'tcx>, body: &Body<'tcx>, cold_hints: bool) -> Vec<bool> {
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

    let cold_from_entry = forward_cold_blocks(tcx, body, &entry, cold_hints);

    blocks
        .iter_enumerated()
        .map(|(bb, data)| {
            !data.is_cleanup
                && matches!(
                    data.terminator.kind,
                    TerminatorKind::Call { .. } | TerminatorKind::Drop { .. }
                )
                && (entry[bb.as_usize()] == Exit::Cold
                    || cold_from_entry
                        .as_ref()
                        .is_some_and(|flags| flags[bb.as_usize()])
                    || before_terminator(tcx, body, &data.terminator.kind, &entry) == Exit::Cold)
        })
        .collect()
}

/// Forward must-analysis for blocks reached exclusively through `core::hint::cold_path()` (with
/// `cold_hints`) or through a block whose entry is already `Exit::Cold` (e.g., drop chains after
/// `_0 = Err(..)`).
fn forward_cold_blocks<'tcx>(
    tcx: TyCtxt<'tcx>,
    body: &Body<'tcx>,
    entry: &[Exit],
    cold_hints: bool,
) -> Option<Vec<bool>> {
    let blocks = &body.basic_blocks;
    let mut has_seed = false;
    let seeds_cold: Vec<bool> = blocks
        .iter_enumerated()
        .map(|(bb, data)| {
            let seed = !data.is_cleanup
                && (entry[bb.as_usize()] == Exit::Cold
                    || (cold_hints
                        && matches!(
                            &data.terminator.kind,
                            TerminatorKind::Call { func, .. } if is_cold_path_hint(tcx, body, func)
                        )));
            has_seed |= seed;
            seed
        })
        .collect();
    if !has_seed {
        return None;
    }

    let preds = normal_predecessors(body);

    let mut in_cold = vec![true; blocks.len()];
    in_cold[mir::START_BLOCK.as_usize()] = false;
    let mut changed = true;
    while changed {
        changed = false;
        for (bb, data) in blocks.iter_enumerated() {
            let u = bb.as_usize();
            if data.is_cleanup || u == mir::START_BLOCK.as_usize() {
                continue;
            }
            let next =
                !preds[u].is_empty() && preds[u].iter().all(|&p| in_cold[p] || seeds_cold[p]);
            if next != in_cold[u] {
                in_cold[u] = next;
                changed = true;
            }
        }
    }
    Some(in_cold)
}

/// Whether `func` is `core::hint::cold_path` or the `cold_path` intrinsic that it calls.
fn is_cold_path_hint<'tcx>(tcx: TyCtxt<'tcx>, body: &Body<'tcx>, func: &Operand<'tcx>) -> bool {
    let TyKind::FnDef(def_id, _) = *func.ty(body, tcx).kind() else {
        return false;
    };
    if tcx
        .intrinsic(def_id)
        .is_some_and(|intrinsic| intrinsic.name == ty::Intrinsic::Rustc(sym::cold_path))
    {
        return true;
    }
    // `core::hint::cold_path`: a function `cold_path` of the module `hint` at the root of `core`.
    SysrootCrate::of(tcx, def_id.krate) == Some(SysrootCrate::Core)
        && tcx.opt_item_name(def_id) == Some(sym::cold_path)
        && tcx.opt_parent(def_id).is_some_and(|module| {
            tcx.opt_item_name(module) == Some(sym::hint)
                && tcx.opt_parent(module).is_some_and(DefId::is_crate_root)
        })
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
                Rvalue::Aggregate(aggregate, operands) => match **aggregate {
                    AggregateKind::Adt(adt, variant, ..) => {
                        let variant = tcx.adt_def(adt).variant(variant);
                        if is_result_err(tcx, adt, variant.name) {
                            Exit::Cold
                        } else if tcx.is_lang_item(variant.def_id, LangItem::PollReady)
                            && let [Operand::Copy(src) | Operand::Move(src)] =
                                operands.raw.as_slice()
                            && src.projection.is_empty()
                        {
                            // A future completes with the value it wraps: an error when it is
                            // `Err`.
                            Exit::PendingReturn(src.local)
                        } else {
                            Exit::Hot
                        }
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
