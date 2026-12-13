//! The lowering of MIR bodies to the control-flow graphs of the abstract interpreter, and the
//! blocks that run on every normal path.

mod loops;
mod symbolic;

use self::loops::{DetectedLoop, detect_counted_loops, detect_range_locals, loop_safe_to_collapse};
use self::symbolic::SymbolicCounts;
use crate::rustc_util::{
    const_array_len, is_alloc_or_std_crate, is_plain_or_deref_place, operand_plain_local,
};
use heapguard_analysis::{
    BinArithOp, CowState, EdgeId, LocalId, LocalOrConst, MiniBlock, MiniBlockId, MiniCfg, MiniOp,
};
use heapguard_models::{AbstractSize, CollectionOp};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_middle::mir::{
    self, AggregateKind, BasicBlock, BinOp, Body, Operand, Rvalue, StatementKind, TerminatorKind,
};
use rustc_middle::ty::{self, TyCtxt, TyKind, TypingEnv};
use rustc_span::Spanned;

/// Metadata about a resolved collection or unknown `&mut` call terminator in a MIR basic block.
#[derive(Debug, Clone)]
pub enum MirBlockCall {
    /// A modeled collection operation tracked by the abstract interpreter.
    Collection {
        edge_id: EdgeId,
        op: CollectionOp,
        elem_size: AbstractSize,
    },
    /// An unmodeled call taking `&mut`: conservatively invalidates its arguments.
    UnknownMutator,
    /// The drop of a heap-owning value, free when the interpreter proves it holds no buffer.
    Drop { edge_id: EdgeId },
}

/// Dense `cfglib::RootedView` over MIR basic blocks that can reach a normal `Return` terminator.
struct MirNormalReturnCfg {
    bound: usize,
    live: Vec<usize>,
    succs: Vec<Vec<usize>>,
    preds: Vec<Vec<usize>>,
    root: usize,
}

impl cfglib::GraphView for MirNormalReturnCfg {
    type NodeId = usize;

    fn node_bound(&self) -> usize {
        self.bound
    }

    fn node_ids(&self) -> impl Iterator<Item = usize> + '_ {
        self.live.iter().copied()
    }

    fn successors(&self, node: usize) -> impl Iterator<Item = usize> + '_ {
        self.succs[node].iter().copied()
    }

    fn predecessors(&self, node: usize) -> impl Iterator<Item = usize> + '_ {
        self.preds[node].iter().copied()
    }
}

impl cfglib::RootedView for MirNormalReturnCfg {
    fn root(&self) -> usize {
        self.root
    }
}

/// Compute the set of basic blocks that MUST execute on every normal return path
/// (post-dominators of `START_BLOCK` over the normal-return-reaching subgraph)
/// using `cfglib::PostDominatorTree`.
///
/// Used for sound `must`-effect accumulation in the interprocedural solver!
#[must_use]
pub fn compute_must_execute_blocks(body: &Body<'_>) -> FxHashSet<BasicBlock> {
    let n = body.basic_blocks.len();
    if n == 0 {
        return FxHashSet::default();
    }

    // Build reverse normal-path edges (excluding unwind cleanup blocks) to find every block
    // that can reach a `TerminatorKind::Return` block (so diverging panic/unreachable blocks
    // never poison normal-exit post-dominators).
    let mut rev_edges = vec![Vec::new(); n];
    let mut can_reach_return = vec![false; n];
    let mut worklist = std::collections::VecDeque::new();

    for (bb, data) in body.basic_blocks.iter_enumerated() {
        if data.is_cleanup {
            continue;
        }
        let u = bb.as_usize();
        if matches!(data.terminator.kind, TerminatorKind::Return) {
            can_reach_return[u] = true;
            worklist.push_back(u);
        }
        for succ in data.terminator.successors() {
            if !body.basic_blocks[succ].is_cleanup {
                rev_edges[succ.as_usize()].push(u);
            }
        }
    }

    while let Some(v) = worklist.pop_front() {
        for &u in &rev_edges[v] {
            if !can_reach_return[u] {
                can_reach_return[u] = true;
                worklist.push_back(u);
            }
        }
    }

    let start = mir::START_BLOCK.as_usize();
    if !can_reach_return[start] {
        // Function never returns normally (e.g. `-> !` / infinite loop): stay conservative.
        return FxHashSet::default();
    }

    let mut live = Vec::new();
    let mut succs = vec![Vec::new(); n];
    let mut preds = vec![Vec::new(); n];
    for (bb, data) in body.basic_blocks.iter_enumerated() {
        let u = bb.as_usize();
        if !can_reach_return[u] {
            continue;
        }
        live.push(u);
        for succ in data.terminator.successors() {
            let v = succ.as_usize();
            if can_reach_return[v] {
                succs[u].push(v);
                preds[v].push(u);
            }
        }
    }

    let cfg = MirNormalReturnCfg {
        bound: n,
        live,
        succs,
        preds,
        root: start,
    };
    let pdom = cfglib::PostDominatorTree::compute(&cfg);

    // Walk immediate post-dominators from `START_BLOCK` up to `PostNode::Exit` in O(depth).
    let mut must_blocks = FxHashSet::default();
    let mut cur = start;
    while must_blocks.insert(BasicBlock::from_usize(cur)) {
        match pdom.ipdom(cur) {
            Some(cfglib::PostNode::Node(next)) => cur = next,
            Some(cfglib::PostNode::Exit) | None => break,
        }
    }
    must_blocks
}

/// Extract a human-readable source parameter name for a local (following trivial copy locals)
/// if present in MIR debug info (used for symbolic allocation sizes like `count * 8 bytes`).
#[must_use]
pub fn local_debug_name(body: &Body<'_>, target: mir::Local) -> Option<String> {
    let mut cur = target;
    for _ in 0..4 {
        for info in &body.var_debug_info {
            if let mir::VarDebugInfoContents::Place(place) = &info.value
                && place.local == cur
                && place.projection.is_empty()
            {
                return Some(info.name.as_str().to_owned());
            }
        }
        // Trace back trivial `_cur = Copy(_src) | Move(_src)`
        let mut prev = None;
        for bb in body.basic_blocks.iter() {
            for stmt in &bb.statements {
                if let StatementKind::Assign(assign) = &stmt.kind
                    && let (place, Rvalue::Use(Operand::Copy(src) | Operand::Move(src), _)) =
                        &**assign
                    && place.local == cur
                    && place.projection.is_empty()
                    && src.projection.is_empty()
                {
                    prev = Some(src.local);
                }
            }
        }
        match prev {
            Some(p) if p != cur => cur = p,
            _ => break,
        }
    }
    None
}

/// Lower a MIR `Body` into a true compiler-independent `MiniCfg` preserving branches,
/// binary integer arithmetic, string literal / fixed-array lengths, and collapsed counted loops!
#[must_use]
pub fn lower_mir_to_cfg<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &Body<'tcx>,
    block_calls: &FxHashMap<BasicBlock, MirBlockCall>,
) -> MiniCfg {
    let range_bounds = detect_range_locals(tcx, typing_env, body);
    let loops = detect_counted_loops(tcx, body, &range_bounds);
    let syms = SymbolicCounts::compute(tcx, body, block_calls);
    let lowering = Lowering {
        tcx,
        typing_env,
        body,
        block_calls,
        syms: &syms,
    };

    let mut loop_body_blocks: FxHashSet<BasicBlock> = FxHashSet::default();
    let mut loop_by_header: FxHashMap<BasicBlock, &DetectedLoop> = FxHashMap::default();
    for lp in &loops {
        if !loop_safe_to_collapse(lp, body, block_calls) {
            continue;
        }
        loop_by_header.insert(lp.header, lp);
        for &bb in &lp.body_blocks {
            loop_body_blocks.insert(bb);
        }
    }

    let mut blocks = Vec::new();
    for (bb, bb_data) in body.basic_blocks.iter_enumerated() {
        if bb_data.is_cleanup {
            continue;
        }
        if loop_body_blocks.contains(&bb) && !loop_by_header.contains_key(&bb) {
            continue;
        }

        if let Some(lp) = loop_by_header.get(&bb) {
            // Collapse counted loop into one summary block pointing directly to its exit block(s)!
            let mut inner_ops = Vec::new();
            let mut loop_all: FxHashSet<BasicBlock> = lp.body_blocks.iter().copied().collect();
            loop_all.insert(lp.header);

            // The header defines locals too (the `&mut` borrow of the iterator, the item).
            lowering.block_ops(bb, bb_data, &mut inner_ops);
            for &inner_bb in &lp.body_blocks {
                if let Some(inner_data) = body.basic_blocks.get(inner_bb)
                    && !inner_data.is_cleanup
                {
                    lowering.block_ops(inner_bb, inner_data, &mut inner_ops);
                }
            }

            let mut exits = Vec::new();
            for &member in &loop_all {
                for succ in body.basic_blocks[member].terminator.successors() {
                    if !body.basic_blocks[succ].is_cleanup && !loop_all.contains(&succ) {
                        let sid = MiniBlockId(succ.as_u32());
                        if !exits.contains(&sid) {
                            exits.push(sid);
                        }
                    }
                }
            }

            blocks.push(MiniBlock {
                id: MiniBlockId(bb.as_u32()),
                ops: inner_ops,
                successors: exits,
                loop_trip_count: Some(lp.trip_count),
                is_return: false,
            });
            continue;
        }

        let mut ops = Vec::new();
        if bb == mir::START_BLOCK {
            ops.extend(syms.param_ops(body));
        }
        if let Some(iter) = syms.yielded(bb) {
            ops.push(MiniOp::IterYielded { iter });
        }
        lowering.block_ops(bb, bb_data, &mut ops);
        ops.extend(
            syms.entries(bb)
                .iter()
                .map(|&iter| MiniOp::LoopEntry { iter }),
        );

        let successors: Vec<MiniBlockId> = bb_data
            .terminator
            .successors()
            .filter(|&s| !body.basic_blocks[s].is_cleanup)
            .map(|s| MiniBlockId(s.as_u32()))
            .collect();
        let is_return = matches!(bb_data.terminator.kind, TerminatorKind::Return);

        blocks.push(MiniBlock {
            id: MiniBlockId(bb.as_u32()),
            ops,
            successors,
            loop_trip_count: None,
            is_return,
        });
    }

    MiniCfg {
        entry: MiniBlockId(mir::START_BLOCK.as_u32()),
        blocks,
        return_local: LocalId(mir::RETURN_PLACE.as_u32()),
    }
}

/// The facts of one body that the lowering of each of its blocks reads.
struct Lowering<'a, 'tcx> {
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &'a Body<'tcx>,
    block_calls: &'a FxHashMap<BasicBlock, MirBlockCall>,
    syms: &'a SymbolicCounts,
}

impl<'tcx> Lowering<'_, 'tcx> {
    /// Appends the operations of block `bb` to `out`. Every definition of a local becomes an
    /// operation, so no local keeps the abstract value of an earlier definition.
    fn block_ops(
        &self,
        bb: BasicBlock,
        bb_data: &mir::BasicBlockData<'tcx>,
        out: &mut Vec<MiniOp>,
    ) {
        let tcx = self.tcx;
        for stmt in &bb_data.statements {
            if let StatementKind::Assign(assign) = &stmt.kind {
                let (place, rvalue) = &**assign;
                if !place.projection.is_empty() {
                    // A write into a field or through a reference changes what the local holds
                    // or refers to.
                    out.push(MiniOp::InvalidateLocal {
                        local: LocalId(place.local.as_u32()),
                    });
                    continue;
                }
                let dest = LocalId(place.local.as_u32());
                let before = out.len();
                self.rvalue_ops(dest, rvalue, out);
                if out.len() == before {
                    out.push(MiniOp::Forget { local: dest });
                }
                out.extend(self.syms.assign_op(tcx, place.local, rvalue));
            }
        }

        match &bb_data.terminator.kind {
            TerminatorKind::Call {
                func,
                args,
                destination,
                ..
            } => self.call_ops(bb, func, args, *destination, out),
            TerminatorKind::Drop { place, .. } => {
                if let Some(MirBlockCall::Drop { edge_id }) = self.block_calls.get(&bb)
                    && place.projection.is_empty()
                {
                    out.push(MiniOp::Drop {
                        edge_id: *edge_id,
                        local: LocalId(place.local.as_u32()),
                    });
                }
            }
            _ => {}
        }
    }

    /// The operations of a call: its destination loses its value before a modeled collection
    /// operation gives it a new one.
    fn call_ops(
        &self,
        bb: BasicBlock,
        func: &Operand<'tcx>,
        args: &[Spanned<Operand<'tcx>>],
        destination: mir::Place<'tcx>,
        out: &mut Vec<MiniOp>,
    ) {
        let plain_dest = destination
            .projection
            .is_empty()
            .then(|| LocalId(destination.local.as_u32()));
        match plain_dest {
            Some(local) => out.push(MiniOp::Forget { local }),
            None => out.push(MiniOp::InvalidateLocal {
                local: LocalId(destination.local.as_u32()),
            }),
        }
        match self.block_calls.get(&bb) {
            Some(MirBlockCall::UnknownMutator) => {
                for arg in args {
                    if let Some(local) = operand_local(&arg.node) {
                        out.push(MiniOp::InvalidateLocal { local });
                    }
                }
            }
            Some(MirBlockCall::Collection {
                edge_id,
                op,
                elem_size,
            }) => {
                let (receiver, arg_int, const_arg) =
                    extract_collection_call_args(self.tcx, self.typing_env, *op, args);
                out.push(MiniOp::CollectionCall {
                    edge_id: *edge_id,
                    op: *op,
                    receiver,
                    dest: plain_dest,
                    arg_int,
                    const_arg,
                    elem_size: elem_size.clone(),
                });
            }
            Some(MirBlockCall::Drop { .. }) | None => {}
        }
        if plain_dest.is_some() {
            out.extend(self.syms.call_op(self.tcx, destination.local, func, args));
        }
    }

    /// The operation of `dest = rvalue`, when the interpreter models the value.
    fn rvalue_ops(&self, dest: LocalId, rvalue: &Rvalue<'tcx>, out: &mut Vec<MiniOp>) {
        let Self {
            tcx,
            typing_env,
            body,
            ..
        } = *self;
        match rvalue {
            Rvalue::Use(Operand::Constant(c), _) => {
                if let Some(val) = eval_const_u64(tcx, typing_env, c.const_) {
                    out.push(MiniOp::AssignConstInt { dest, value: val });
                } else if let Some(len) = eval_const_str_len(tcx, typing_env, c.const_) {
                    out.push(MiniOp::AssignConstInt { dest, value: len });
                }
            }
            Rvalue::Use(Operand::Copy(src) | Operand::Move(src), _) => {
                // Handle both direct copies (`_b = copy _a`) and checked-arithmetic tuple
                // extraction (`_b = copy (_tmp.0)` from `AddWithOverflow`/`MulWithOverflow`).
                let is_direct_or_field0 = src.projection.is_empty()
                    || matches!(
                        src.projection.as_slice(),
                        [mir::ProjectionElem::Field(f, _)] if f.as_usize() == 0
                    );
                if is_direct_or_field0 {
                    out.push(MiniOp::AssignCopy {
                        dest,
                        src: LocalId(src.local.as_u32()),
                    });
                }
            }
            Rvalue::BinaryOp(binop, ops_pair) => {
                let arith = match binop {
                    BinOp::Add | BinOp::AddUnchecked | BinOp::AddWithOverflow => {
                        Some(BinArithOp::Add)
                    }
                    BinOp::Sub | BinOp::SubUnchecked | BinOp::SubWithOverflow => {
                        Some(BinArithOp::Sub)
                    }
                    BinOp::Mul | BinOp::MulUnchecked | BinOp::MulWithOverflow => {
                        Some(BinArithOp::Mul)
                    }
                    _ => None,
                };
                if let Some(op) = arith
                    && let (Some(lhs), Some(rhs)) = (
                        operand_loc_or_const(tcx, typing_env, &ops_pair.0),
                        operand_loc_or_const(tcx, typing_env, &ops_pair.1),
                    )
                {
                    out.push(MiniOp::AssignBinOp { dest, op, lhs, rhs });
                }
            }
            Rvalue::Cast(
                mir::CastKind::PointerCoercion(ty::adjustment::PointerCoercion::Unsize, _),
                op,
                _,
            ) => {
                // Track fixed-size array length when coercing `&[T; N]` to `&[T]` (e.g. `extend_from_slice(&[1, 2, 3])`)
                if let Some(n) = const_array_len(tcx, op.ty(body, tcx)) {
                    out.push(MiniOp::AssignConstInt { dest, value: n });
                }
            }
            Rvalue::Ref(_, _, target) | Rvalue::RawPtr(_, target) => {
                if is_plain_or_deref_place(target) {
                    out.push(MiniOp::AssignRef {
                        dest,
                        target: LocalId(target.local.as_u32()),
                    });
                }
            }
            Rvalue::Aggregate(kind, fields) => {
                if let AggregateKind::Adt(adt_def_id, variant_idx, _, _, _) = kind.as_ref()
                    && is_alloc_or_std_crate(tcx, *adt_def_id)
                    && tcx
                        .opt_item_name(*adt_def_id)
                        .is_some_and(|n| n.as_str() == "Cow")
                {
                    let adt = tcx.adt_def(*adt_def_id);
                    let variant_name = adt.variant(*variant_idx).name.as_str();
                    let state = match variant_name {
                        "Borrowed" => {
                            // `Cow::Borrowed("")` never allocates on `to_mut`/`into_owned`.
                            let is_empty_str = fields.raw.first().is_some_and(|op| {
                                local_const_str_len(tcx, typing_env, body, op) == Some(0)
                            });
                            if is_empty_str {
                                CowState::Owned
                            } else {
                                CowState::Borrowed
                            }
                        }
                        "Owned" => CowState::Owned,
                        _ => CowState::Unknown,
                    };
                    out.push(MiniOp::AssignCowVariant { dest, state });
                }
            }
            _ => {}
        }
    }
}

fn operand_loc_or_const<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    op: &Operand<'tcx>,
) -> Option<LocalOrConst> {
    if let Some(c) = operand_const_u64(tcx, typing_env, op) {
        return Some(LocalOrConst::Const(c));
    }
    operand_local(op).map(LocalOrConst::Local)
}

fn extract_collection_call_args<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    op: CollectionOp,
    args: &[Spanned<Operand<'tcx>>],
) -> (Option<LocalId>, Option<LocalId>, Option<u64>) {
    match op {
        CollectionOp::VecNew
        | CollectionOp::StringNew
        | CollectionOp::VecDequeNew
        | CollectionOp::HashMapNew => (None, None, None),
        CollectionOp::VecWithCapacity
        | CollectionOp::StringWithCapacity
        | CollectionOp::VecDequeWithCapacity
        | CollectionOp::HashMapWithCapacity => {
            let first = args.first().map(|a| &a.node);
            let local = first.and_then(operand_local);
            let const_val = first.and_then(|o| operand_const_u64(tcx, typing_env, o));
            (None, local, const_val)
        }
        CollectionOp::VecPush
        | CollectionOp::StringPush
        | CollectionOp::VecDequePush
        | CollectionOp::HashMapInsert
        | CollectionOp::VecClear
        | CollectionOp::VecPop
        | CollectionOp::StringClear
        | CollectionOp::CowToMut
        | CollectionOp::CowIntoOwned => {
            let recv = args.first().and_then(|a| operand_local(&a.node));
            (recv, None, None)
        }
        CollectionOp::StringPushStr | CollectionOp::VecExtendFromSlice => {
            let recv = args.first().and_then(|a| operand_local(&a.node));
            let second = args.get(1).map(|a| &a.node);
            let local = second.and_then(operand_local);
            let const_str_len = second.and_then(|o| operand_const_str_len(tcx, typing_env, o));
            (recv, local, const_str_len)
        }
        CollectionOp::VecReserve
        | CollectionOp::StringReserve
        | CollectionOp::HashMapReserve
        | CollectionOp::VecTruncate
        | CollectionOp::VecResize => {
            let recv = args.first().and_then(|a| operand_local(&a.node));
            let second = args.get(1).map(|a| &a.node);
            let local = second.and_then(operand_local);
            let const_val = second.and_then(|o| operand_const_u64(tcx, typing_env, o));
            (recv, local, const_val)
        }
        _ => (
            args.first().and_then(|a| operand_local(&a.node)),
            None,
            None,
        ),
    }
}

pub(super) fn operand_local(op: &Operand<'_>) -> Option<LocalId> {
    operand_plain_local(op).map(|local| LocalId(local.as_u32()))
}

#[must_use]
pub fn operand_const_u64<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    op: &Operand<'tcx>,
) -> Option<u64> {
    match op {
        Operand::Constant(c) => eval_const_u64(tcx, typing_env, c.const_),
        _ => None,
    }
}

/// Extract the exact byte length of a constant `&str` literal operand (for `String::push_str`).
#[must_use]
pub fn operand_const_str_len<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    op: &Operand<'tcx>,
) -> Option<u64> {
    let Operand::Constant(c) = op else {
        return None;
    };
    eval_const_str_len(tcx, typing_env, c.const_)
}

/// The exact byte length of a constant `&str` operand, following single-assignment local
/// temporaries and reborrows (`"".to_owned()`, `Cow::Borrowed("")`).
#[must_use]
pub fn local_const_str_len<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &Body<'tcx>,
    op: &Operand<'tcx>,
) -> Option<u64> {
    if let Some(len) = operand_const_str_len(tcx, typing_env, op) {
        return Some(len);
    }
    let (Operand::Copy(p) | Operand::Move(p)) = op else {
        return None;
    };
    if !p.projection.is_empty() {
        return None;
    }
    let mut cur = p.local;
    for _ in 0..4 {
        let mut single_rhs = None;
        let mut count = 0usize;
        for bb_data in body.basic_blocks.iter() {
            for stmt in &bb_data.statements {
                if let StatementKind::Assign(assign) = &stmt.kind
                    && assign.0.local == cur
                    && assign.0.projection.is_empty()
                {
                    count += 1;
                    single_rhs = Some(&assign.1);
                }
            }
        }
        if count != 1 {
            return None;
        }
        match single_rhs? {
            Rvalue::Use(rhs_op, _) => {
                if let Some(len) = operand_const_str_len(tcx, typing_env, rhs_op) {
                    return Some(len);
                }
                let (Operand::Copy(src) | Operand::Move(src)) = rhs_op else {
                    return None;
                };
                if !src.projection.is_empty() || src.local == cur {
                    return None;
                }
                cur = src.local;
            }
            Rvalue::Ref(_, _, src)
                if src.projection.is_empty()
                    || matches!(src.projection.as_slice(), [mir::ProjectionElem::Deref]) =>
            {
                if src.local == cur {
                    return None;
                }
                cur = src.local;
            }
            _ => return None,
        }
    }
    None
}

fn eval_const_str_len<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    c: mir::Const<'tcx>,
) -> Option<u64> {
    if ty::TypeVisitableExt::has_param(&c) || ty::TypeVisitableExt::has_escaping_bound_vars(&c) {
        return None;
    }
    let ty = c.ty();
    let is_str_ref = matches!(ty.kind(), TyKind::Ref(_, inner, _) if inner.is_str());
    if !is_str_ref {
        return None;
    }
    let val = c.eval(tcx, typing_env, rustc_span::DUMMY_SP).ok()?;
    match val {
        mir::ConstValue::Slice { meta, .. } => Some(meta),
        _ => None,
    }
}

pub(super) fn eval_const_u64<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    c: mir::Const<'tcx>,
) -> Option<u64> {
    if ty::TypeVisitableExt::has_param(&c) || ty::TypeVisitableExt::has_escaping_bound_vars(&c) {
        return None;
    }
    match c.ty().kind() {
        TyKind::Uint(_) => c
            .try_eval_bits(tcx, typing_env)
            .and_then(|bits| u64::try_from(bits).ok()),
        TyKind::Int(_) => {
            let scalar = c.try_eval_scalar_int(tcx, typing_env)?;
            let val = scalar.to_int(scalar.size());
            u64::try_from(val).ok()
        }
        _ => None,
    }
}
