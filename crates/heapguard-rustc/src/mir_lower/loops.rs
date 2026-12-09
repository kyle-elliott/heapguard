//! Counted-loop detection and bounded iterator-adapter trip-count analysis for MIR lowering.

use super::{MirCollectionCallInfo, eval_const_u64, operand_const_u64, operand_local};
use heapguard_analysis::{Interval, LocalId};
use heapguard_models::CollectionOp;
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_middle::mir::{
    self, AggregateKind, BasicBlock, Body, Operand, Rvalue, StatementKind, TerminatorKind,
};
use rustc_middle::ty::{self, TyCtxt, TyKind, TypingEnv};
use rustc_span::Spanned;

/// A natural loop driven by `Iterator::next` with a statically bounded trip count.
#[derive(Debug, Clone)]
pub(super) struct DetectedLoop {
    pub(super) header: BasicBlock,
    pub(super) body_blocks: Vec<BasicBlock>,
    pub(super) trip_count: Interval,
    pub(super) has_inner_back_edge: bool,
}

/// Whether collapsing `lp`'s body into a single linear `MiniBlock` with `lp.trip_count` is sound:
/// - Rejects any loop that contains an inner loop (counted or uncounted), since flattening would
///   drop the inner loop's multiplier.
/// - Rejects branching loop bodies that contain capacity-freeing or length-shrinking operations
///   (`clear`, `pop`, `truncate`, `resize`, `reserve`, or unknown `&mut` mutators), since
///   flattening a conditional `clear()`/`reserve()` as unconditional is unsound.
pub(super) fn loop_safe_to_collapse(
    lp: &DetectedLoop,
    body: &Body<'_>,
    block_calls: &FxHashMap<BasicBlock, MirCollectionCallInfo>,
) -> bool {
    if lp.has_inner_back_edge {
        return false;
    }
    let body_set: FxHashSet<BasicBlock> = lp.body_blocks.iter().copied().collect();
    let has_internal_branch = lp.body_blocks.iter().any(|&bb| {
        let succs_in_body = body.basic_blocks[bb]
            .terminator
            .successors()
            .filter(|s| {
                !body.basic_blocks[*s].is_cleanup && (body_set.contains(s) || *s == lp.header)
            })
            .count();
        succs_in_body > 1
    });
    if has_internal_branch {
        for &bb in &lp.body_blocks {
            if let Some(info) = block_calls.get(&bb)
                && (info.is_unknown_mutator
                    || matches!(
                        info.op,
                        CollectionOp::VecClear
                            | CollectionOp::StringClear
                            | CollectionOp::VecPop
                            | CollectionOp::VecTruncate
                            | CollectionOp::VecResize
                            | CollectionOp::VecReserve
                            | CollectionOp::StringReserve
                            | CollectionOp::HashMapReserve
                    ))
            {
                return false;
            }
        }
    }
    true
}

/// Joins a constant value into `map`: conflicting or non-constant assignments poison to `None`.
fn join_const_slot<T: PartialEq + Copy>(
    map: &mut FxHashMap<LocalId, Option<T>>,
    dest: LocalId,
    val: Option<T>,
) {
    match map.entry(dest) {
        std::collections::hash_map::Entry::Vacant(e) => {
            e.insert(val);
        }
        std::collections::hash_map::Entry::Occupied(mut e) => {
            if *e.get() != val {
                *e.get_mut() = None;
            }
        }
    }
}

/// Detect `Range { start, end }`, `RangeInclusive`, fixed-size array iterators, and bounded
/// iterator adapters (`rev`, `enumerate`, `copied`, `cloned`, `filter`, `take`, `skip`, `map`)
/// with sound single-value/poisoned lattice tracking across branches.
pub(super) fn detect_range_locals<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &Body<'tcx>,
) -> FxHashMap<LocalId, Interval> {
    let mut const_ints: FxHashMap<LocalId, Option<u64>> = FxHashMap::default();
    let mut ranges: FxHashMap<LocalId, Option<Interval>> = FxHashMap::default();

    // Parameters are unknown runtime inputs; a conditional assignment in one branch must not
    // turn a parameter into a constant.
    for param_idx in 1..=body.arg_count {
        let id = LocalId(u32::try_from(param_idx).unwrap_or(0));
        const_ints.insert(id, None);
        ranges.insert(id, None);
    }

    for (_, bb_data) in mir::traversal::reverse_postorder(body) {
        if bb_data.is_cleanup {
            continue;
        }
        for stmt in &bb_data.statements {
            if let StatementKind::Assign(assign) = &stmt.kind {
                step_range_assign(
                    tcx,
                    typing_env,
                    &assign.0,
                    &assign.1,
                    &mut const_ints,
                    &mut ranges,
                );
            }
        }

        if let TerminatorKind::Call {
            func,
            args,
            destination,
            ..
        } = &bb_data.terminator.kind
        {
            let dest = LocalId(destination.local.as_u32());
            let matched =
                eval_iter_call_range(tcx, typing_env, body, func, args, &const_ints, &ranges);
            join_const_slot(&mut ranges, dest, matched);
            const_ints.insert(dest, None);
        }
    }

    ranges
        .into_iter()
        .filter_map(|(k, v)| v.map(|iv| (k, iv)))
        .collect()
}

fn step_range_assign<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    place: &mir::Place<'tcx>,
    rvalue: &Rvalue<'tcx>,
    const_ints: &mut FxHashMap<LocalId, Option<u64>>,
    ranges: &mut FxHashMap<LocalId, Option<Interval>>,
) {
    let dest = LocalId(place.local.as_u32());
    if !place.projection.is_empty() {
        const_ints.insert(dest, None);
        ranges.insert(dest, None);
        return;
    }
    match rvalue {
        Rvalue::Use(Operand::Constant(c), _) => {
            let val = eval_const_u64(tcx, typing_env, c.const_);
            join_const_slot(const_ints, dest, val);
            ranges.insert(dest, None);
        }
        Rvalue::Use(Operand::Copy(src) | Operand::Move(src), _) if src.projection.is_empty() => {
            let src_id = LocalId(src.local.as_u32());
            let cv = const_ints.get(&src_id).copied().flatten();
            let rv = ranges.get(&src_id).copied().flatten();
            join_const_slot(const_ints, dest, cv);
            join_const_slot(ranges, dest, rv);
        }
        Rvalue::Ref(_, _, target)
            if target.projection.is_empty()
                || matches!(target.projection.as_slice(), [mir::ProjectionElem::Deref]) =>
        {
            let target_id = LocalId(target.local.as_u32());
            let rv = ranges.get(&target_id).copied().flatten();
            join_const_slot(ranges, dest, rv);
            const_ints.insert(dest, None);
        }
        Rvalue::Aggregate(kind, fields) => {
            let matched = eval_aggregate_range(tcx, typing_env, kind, &fields.raw, const_ints);
            join_const_slot(ranges, dest, matched);
            const_ints.insert(dest, None);
        }
        _ => {
            const_ints.insert(dest, None);
            ranges.insert(dest, None);
        }
    }
}

fn eval_aggregate_range<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    kind: &AggregateKind<'tcx>,
    fields: &[Operand<'tcx>],
    const_ints: &FxHashMap<LocalId, Option<u64>>,
) -> Option<Interval> {
    if let AggregateKind::Adt(adt_id, _, _, _, _) = kind {
        let path = tcx.def_path_str(*adt_id);
        if (path == "core::ops::range::Range" || path == "std::ops::Range") && fields.len() == 2 {
            let mut it = fields.iter();
            let f0 = it.next()?;
            let f1 = it.next()?;
            let start = resolve_op_u64(tcx, typing_env, f0, const_ints)?;
            let end = resolve_op_u64(tcx, typing_env, f1, const_ints)?;
            return Some(Interval::exact(end.saturating_sub(start)));
        }
        if (path == "core::ops::range::RangeInclusive" || path == "std::ops::RangeInclusive")
            && fields.len() >= 2
        {
            let mut it = fields.iter();
            let f0 = it.next()?;
            let f1 = it.next()?;
            let start = resolve_op_u64(tcx, typing_env, f0, const_ints)?;
            let end = resolve_op_u64(tcx, typing_env, f1, const_ints)?;
            return inclusive_trip_count(start, end).map(Interval::exact);
        }
    } else if matches!(kind, AggregateKind::Array(_)) {
        return Some(Interval::exact(fields.len() as u64));
    }
    None
}

fn eval_iter_call_range<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &Body<'tcx>,
    func: &Operand<'tcx>,
    args: &[Spanned<Operand<'tcx>>],
    const_ints: &FxHashMap<LocalId, Option<u64>>,
    ranges: &FxHashMap<LocalId, Option<Interval>>,
) -> Option<Interval> {
    let fn_path = call_func_def_path(tcx, func)?;
    if !fn_path.starts_with("core::")
        && !fn_path.starts_with("std::")
        && !fn_path.starts_with("alloc::")
    {
        return None;
    }
    let first_range = args
        .first()
        .and_then(|a| operand_local(&a.node))
        .and_then(|l| ranges.get(&l).copied().flatten());
    if fn_path.ends_with("::into_iter") || fn_path.ends_with("::iter") {
        return first_range.or_else(|| {
            let first = args.first()?;
            let arg_ty = first.node.ty(body, tcx).peel_refs();
            if let TyKind::Array(_, len_const) = arg_ty.kind()
                && !ty::TypeVisitableExt::has_param(len_const)
                && !ty::TypeVisitableExt::has_escaping_bound_vars(len_const)
            {
                return len_const.try_to_target_usize(tcx).map(Interval::exact);
            }
            None
        });
    }
    if fn_path.ends_with("::rev")
        || fn_path.ends_with("::enumerate")
        || fn_path.ends_with("::copied")
        || fn_path.ends_with("::cloned")
        || fn_path.ends_with("::fuse")
        || fn_path.ends_with("::peekable")
        || fn_path.ends_with("::map")
    {
        return first_range;
    }
    if fn_path.ends_with("::filter") || fn_path.ends_with("::filter_map") {
        return first_range.map(|iv| Interval {
            min: 0,
            max: iv.max,
        });
    }
    if fn_path.ends_with("::take")
        && let Some(k) = args
            .get(1)
            .and_then(|a| resolve_op_u64(tcx, typing_env, &a.node, const_ints))
    {
        return Some(match first_range {
            Some(iv) => Interval {
                min: iv.min.min(k),
                max: Some(iv.max.map_or(k, |m| m.min(k))),
            },
            None => Interval {
                min: 0,
                max: Some(k),
            },
        });
    }
    if fn_path.ends_with("::skip")
        && let Some(iv) = first_range
        && let Some(k) = args
            .get(1)
            .and_then(|a| resolve_op_u64(tcx, typing_env, &a.node, const_ints))
    {
        return Some(Interval {
            min: iv.min.saturating_sub(k),
            max: iv.max.map(|m| m.saturating_sub(k)),
        });
    }
    if (fn_path == "core::ops::range::RangeInclusive::new"
        || fn_path == "std::ops::RangeInclusive::new")
        && args.len() == 2
    {
        let start = resolve_op_u64(tcx, typing_env, &args[0].node, const_ints)?;
        let end = resolve_op_u64(tcx, typing_env, &args[1].node, const_ints)?;
        return inclusive_trip_count(start, end).map(Interval::exact);
    }
    None
}

fn inclusive_trip_count(start: u64, end: u64) -> Option<u64> {
    if end < start {
        Some(0)
    } else {
        (end - start).checked_add(1)
    }
}

fn resolve_op_u64<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    op: &Operand<'tcx>,
    const_ints: &FxHashMap<LocalId, Option<u64>>,
) -> Option<u64> {
    if let Some(v) = operand_const_u64(tcx, typing_env, op) {
        return Some(v);
    }
    operand_local(op).and_then(|l| const_ints.get(&l).copied().flatten())
}

fn call_func_def_path<'tcx>(tcx: TyCtxt<'tcx>, func: &Operand<'tcx>) -> Option<String> {
    if let Operand::Constant(c) = func
        && let TyKind::FnDef(def_id, _) = c.const_.ty().kind()
    {
        return Some(tcx.def_path_str(*def_id));
    }
    None
}

/// Detect natural loops driven by `Iterator::next(&mut range)` with a known trip count.
pub(super) fn detect_counted_loops<'tcx>(
    tcx: TyCtxt<'tcx>,
    body: &Body<'tcx>,
    range_bounds: &FxHashMap<LocalId, Interval>,
) -> Vec<DetectedLoop> {
    let mut rpo_index: FxHashMap<BasicBlock, usize> = FxHashMap::default();
    let mut preds: FxHashMap<BasicBlock, Vec<BasicBlock>> = FxHashMap::default();

    for (idx, (bb, bb_data)) in mir::traversal::reverse_postorder(body).enumerate() {
        if bb_data.is_cleanup {
            continue;
        }
        rpo_index.insert(bb, idx);
        for succ in bb_data.terminator.successors() {
            if !body.basic_blocks[succ].is_cleanup {
                preds.entry(succ).or_default().push(bb);
            }
        }
    }

    let mut result = Vec::new();
    for (bb, bb_data) in mir::traversal::reverse_postorder(body) {
        if bb_data.is_cleanup {
            continue;
        }
        let TerminatorKind::Call { func, args, .. } = &bb_data.terminator.kind else {
            continue;
        };
        let Some(fn_path) = call_func_def_path(tcx, func) else {
            continue;
        };
        if !fn_path.ends_with("::Iterator::next") && !fn_path.ends_with("::next") {
            continue;
        }

        let Some(iter_arg) = args.first().and_then(|a| operand_local(&a.node)) else {
            continue;
        };
        let trip_count = range_bounds.get(&iter_arg).copied().or_else(|| {
            for stmt in &bb_data.statements {
                if let StatementKind::Assign(assign) = &stmt.kind
                    && let (place, Rvalue::Ref(_, _, target)) = &**assign
                    && place.projection.is_empty()
                    && LocalId(place.local.as_u32()) == iter_arg
                    && (target.projection.is_empty()
                        || matches!(target.projection.as_slice(), [mir::ProjectionElem::Deref]))
                {
                    return range_bounds.get(&LocalId(target.local.as_u32())).copied();
                }
            }
            None
        });
        let Some(trip_count) = trip_count else {
            continue;
        };

        let header_rpo = rpo_index[&bb];
        let back_preds: Vec<BasicBlock> = preds
            .get(&bb)
            .into_iter()
            .flatten()
            .copied()
            .filter(|p| rpo_index.get(p).is_some_and(|&pi| pi >= header_rpo))
            .collect();
        if back_preds.is_empty() {
            continue;
        }

        let mut loop_set: FxHashSet<BasicBlock> = FxHashSet::default();
        loop_set.insert(bb);
        let mut worklist = back_preds;
        while let Some(cur) = worklist.pop() {
            if loop_set.insert(cur)
                && let Some(ps) = preds.get(&cur)
            {
                for &p in ps {
                    if !loop_set.contains(&p) {
                        worklist.push(p);
                    }
                }
            }
        }

        let has_inner_back_edge = loop_set.iter().any(|&member| {
            if member == bb {
                return false;
            }
            let member_rpo = rpo_index.get(&member).copied().unwrap_or(0);
            body.basic_blocks[member]
                .terminator
                .successors()
                .any(|succ| {
                    succ != bb
                        && loop_set.contains(&succ)
                        && rpo_index.get(&succ).is_some_and(|&srpo| srpo <= member_rpo)
                })
        });

        let mut body_blocks: Vec<BasicBlock> = loop_set.into_iter().filter(|&b| b != bb).collect();
        body_blocks.sort_by_key(|b| rpo_index.get(b).copied().unwrap_or(usize::MAX));

        result.push(DetectedLoop {
            header: bb,
            body_blocks,
            trip_count,
            has_inner_back_edge,
        });
    }

    result
}
