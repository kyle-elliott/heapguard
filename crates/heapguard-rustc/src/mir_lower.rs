use heapguard_analysis::{
    AbstractVec, BinArithOp, CowState, EdgeId, Interval, LocalId, LocalOrConst, MiniBlock,
    MiniBlockId, MiniCfg, MiniMirBody, MiniOp,
};
use heapguard_models::{AbstractSize, CollectionOp};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_middle::mir::{
    self, AggregateKind, BasicBlock, BinOp, Body, Operand, Place, Rvalue, StatementKind,
    TerminatorKind,
};
use rustc_middle::ty::{self, TyCtxt, TyKind, TypingEnv};
use rustc_span::Spanned;

/// Metadata about a resolved collection call terminator in a MIR basic block.
#[derive(Debug, Clone)]
pub struct MirCollectionCallInfo {
    pub edge_id: EdgeId,
    pub op: CollectionOp,
    pub elem_size: AbstractSize,
    pub is_unknown_mutator: bool,
    /// Optional interprocedural abstract Vec state returned by a helper constructor.
    pub return_vec_state: Option<AbstractVec>,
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
            if let mir::VarDebugInfoContents::Place(place) = &info.value {
                if place.local == cur && place.projection.is_empty() {
                    return Some(info.name.as_str().to_owned());
                }
            }
        }
        // Trace back trivial `_cur = Copy(_src) | Move(_src)`
        let mut prev = None;
        for bb in body.basic_blocks.iter() {
            for stmt in &bb.statements {
                if let StatementKind::Assign(assign) = &stmt.kind {
                    if let (place, Rvalue::Use(Operand::Copy(src) | Operand::Move(src), _)) =
                        &**assign
                    {
                        if place.local == cur
                            && place.projection.is_empty()
                            && src.projection.is_empty()
                        {
                            prev = Some(src.local);
                        }
                    }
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
pub fn lower_mir_to_cfg<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &Body<'tcx>,
    block_calls: &FxHashMap<BasicBlock, MirCollectionCallInfo>,
) -> MiniCfg {
    let range_bounds = detect_range_locals(tcx, typing_env, body);
    let loops = detect_counted_loops(tcx, body, &range_bounds);

    let mut loop_body_blocks: FxHashSet<BasicBlock> = FxHashSet::default();
    let mut loop_by_header: FxHashMap<BasicBlock, &DetectedLoop> = FxHashMap::default();
    for lp in &loops {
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

            for &inner_bb in &lp.body_blocks {
                if let Some(inner_data) = body.basic_blocks.get(inner_bb) {
                    if !inner_data.is_cleanup {
                        lower_block_ops(
                            tcx,
                            typing_env,
                            body,
                            inner_bb,
                            inner_data,
                            block_calls,
                            &mut inner_ops,
                        );
                    }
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
        lower_block_ops(tcx, typing_env, body, bb, bb_data, block_calls, &mut ops);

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

/// Legacy flat lowering kept for direct unit/compatibility use.
pub fn lower_mir_to_mini<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &Body<'tcx>,
    block_calls: &FxHashMap<BasicBlock, MirCollectionCallInfo>,
) -> MiniMirBody {
    let cfg = lower_mir_to_cfg(tcx, typing_env, body, block_calls);
    let mut ops = Vec::new();
    for b in cfg.blocks {
        if let Some(trips) = b.loop_trip_count {
            ops.push(MiniOp::CountedLoop {
                trip_count: trips,
                body: b.ops,
            });
        } else {
            ops.extend(b.ops);
        }
    }
    MiniMirBody { ops }
}

fn lower_block_ops<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &Body<'tcx>,
    bb: BasicBlock,
    bb_data: &mir::BasicBlockData<'tcx>,
    block_calls: &FxHashMap<BasicBlock, MirCollectionCallInfo>,
    out: &mut Vec<MiniOp>,
) {
    for stmt in &bb_data.statements {
        if let StatementKind::Assign(assign) = &stmt.kind {
            let (place, rvalue) = &**assign;
            if !place.projection.is_empty() {
                continue;
            }
            let dest = LocalId(place.local.as_u32());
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
                    if let Some(op) = arith {
                        if let (Some(lhs), Some(rhs)) = (
                            operand_loc_or_const(tcx, typing_env, &ops_pair.0),
                            operand_loc_or_const(tcx, typing_env, &ops_pair.1),
                        ) {
                            out.push(MiniOp::AssignBinOp { dest, op, lhs, rhs });
                        }
                    }
                }
                Rvalue::Cast(
                    mir::CastKind::PointerCoercion(
                        ty::adjustment::PointerCoercion::Unsize,
                        _,
                    ),
                    op,
                    _,
                ) => {
                    // Track fixed-size array length when coercing `&[T; N]` to `&[T]` (e.g. `extend_from_slice(&[1, 2, 3])`)
                    let src_ty = op.ty(body, tcx).peel_refs();
                    if let TyKind::Array(_, len_const) = src_ty.kind() {
                        if !ty::TypeVisitableExt::has_param(len_const)
                            && !ty::TypeVisitableExt::has_escaping_bound_vars(len_const)
                        {
                            if let Some(n) = len_const.try_to_target_usize(tcx) {
                                out.push(MiniOp::AssignConstInt { dest, value: n });
                            }
                        }
                    }
                }
                Rvalue::Ref(_, _, target) | Rvalue::RawPtr(_, target) => {
                    if target.projection.is_empty()
                        || matches!(target.projection.as_slice(), [mir::ProjectionElem::Deref])
                    {
                        out.push(MiniOp::AssignRef {
                            dest,
                            target: LocalId(target.local.as_u32()),
                        });
                    }
                }
                Rvalue::Aggregate(kind, _) => {
                    if let AggregateKind::Adt(adt_def_id, variant_idx, _, _, _) = kind.as_ref() {
                        let path = tcx.def_path_str(*adt_def_id);
                        if path.ends_with("::Cow") || path == "alloc::borrow::Cow" {
                            let adt = tcx.adt_def(*adt_def_id);
                            let variant_name = adt.variant(*variant_idx).name.as_str();
                            let state = match variant_name {
                                "Borrowed" => CowState::Borrowed,
                                "Owned" => CowState::Owned,
                                _ => CowState::Unknown,
                            };
                            out.push(MiniOp::AssignCowVariant { dest, state });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let term = &bb_data.terminator;
    if let TerminatorKind::Call {
        args, destination, ..
    } = &term.kind
    {
        if let Some(info) = block_calls.get(&bb) {
            if let Some(ret_vec) = &info.return_vec_state {
                if destination.projection.is_empty() {
                    out.push(MiniOp::AssignVecState {
                        dest: LocalId(destination.local.as_u32()),
                        state: ret_vec.clone(),
                    });
                }
            }
            if info.is_unknown_mutator {
                for arg in args.iter() {
                    if let Some(local) = operand_local(&arg.node) {
                        out.push(MiniOp::InvalidateLocal { local });
                    }
                }
            } else {
                let dest = if destination.projection.is_empty() {
                    Some(LocalId(destination.local.as_u32()))
                } else {
                    None
                };
                let (receiver, arg_int, const_arg) =
                    extract_collection_call_args(tcx, typing_env, info.op, args);
                out.push(MiniOp::CollectionCall {
                    edge_id: info.edge_id,
                    op: info.op,
                    receiver,
                    dest,
                    arg_int,
                    const_arg,
                    elem_size: info.elem_size.clone(),
                });
            }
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
            let arg0 = args.first().map(|a| &a.node);
            let local = arg0.and_then(operand_local);
            let const_val = arg0.and_then(|o| operand_const_u64(tcx, typing_env, o));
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
            let arg1 = args.get(1).map(|a| &a.node);
            let local = arg1.and_then(operand_local);
            let const_str_len = arg1.and_then(|o| operand_const_str_len(tcx, typing_env, o));
            (recv, local, const_str_len)
        }
        CollectionOp::VecReserve
        | CollectionOp::StringReserve
        | CollectionOp::HashMapReserve
        | CollectionOp::VecTruncate => {
            let recv = args.first().and_then(|a| operand_local(&a.node));
            let arg1 = args.get(1).map(|a| &a.node);
            let local = arg1.and_then(operand_local);
            let const_val = arg1.and_then(|o| operand_const_u64(tcx, typing_env, o));
            (recv, local, const_val)
        }
        _ => (
            args.first().and_then(|a| operand_local(&a.node)),
            None,
            None,
        ),
    }
}

fn operand_local(op: &Operand<'_>) -> Option<LocalId> {
    match op {
        Operand::Copy(Place { local, projection }) | Operand::Move(Place { local, projection })
            if projection.is_empty() =>
        {
            Some(LocalId(local.as_u32()))
        }
        _ => None,
    }
}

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

fn eval_const_u64<'tcx>(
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

#[derive(Debug, Clone)]
struct DetectedLoop {
    header: BasicBlock,
    body_blocks: Vec<BasicBlock>,
    trip_count: Interval,
}

/// Detect `Range { start, end }`, `RangeInclusive`, and fixed-size array iterators with known counts.
fn detect_range_locals<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &Body<'tcx>,
) -> FxHashMap<LocalId, Interval> {
    let mut const_ints: FxHashMap<LocalId, u64> = FxHashMap::default();
    let mut ranges: FxHashMap<LocalId, Interval> = FxHashMap::default();

    for (_, bb_data) in mir::traversal::reverse_postorder(body) {
        if bb_data.is_cleanup {
            continue;
        }
        for stmt in &bb_data.statements {
            if let StatementKind::Assign(assign) = &stmt.kind {
                let (place, rvalue) = &**assign;
                if !place.projection.is_empty() {
                    continue;
                }
                let dest = LocalId(place.local.as_u32());
                match rvalue {
                    Rvalue::Use(Operand::Constant(c), _) => {
                        if let Some(v) = eval_const_u64(tcx, typing_env, c.const_) {
                            const_ints.insert(dest, v);
                        }
                    }
                    Rvalue::Use(Operand::Copy(src) | Operand::Move(src), _)
                        if src.projection.is_empty() =>
                    {
                        let src_id = LocalId(src.local.as_u32());
                        if let Some(&v) = const_ints.get(&src_id) {
                            const_ints.insert(dest, v);
                        }
                        if let Some(&r) = ranges.get(&src_id) {
                            ranges.insert(dest, r);
                        }
                    }
                    Rvalue::Ref(_, _, target)
                        if target.projection.is_empty()
                            || matches!(
                                target.projection.as_slice(),
                                [mir::ProjectionElem::Deref]
                            ) =>
                    {
                        let target_id = LocalId(target.local.as_u32());
                        if let Some(&r) = ranges.get(&target_id) {
                            ranges.insert(dest, r);
                        }
                    }
                    Rvalue::Aggregate(kind, fields) => {
                        if let AggregateKind::Adt(adt_id, _, _, _, _) = kind.as_ref() {
                            let path = tcx.def_path_str(*adt_id);
                            if (path == "core::ops::range::Range" || path == "std::ops::Range")
                                && fields.len() == 2
                            {
                                let mut it = fields.iter();
                                let f0 = it.next().unwrap();
                                let f1 = it.next().unwrap();
                                let start = resolve_op_u64(tcx, typing_env, f0, &const_ints);
                                let end = resolve_op_u64(tcx, typing_env, f1, &const_ints);
                                if let (Some(s), Some(e)) = (start, end) {
                                    ranges.insert(dest, Interval::exact(e.saturating_sub(s)));
                                }
                            } else if (path == "core::ops::range::RangeInclusive"
                                || path == "std::ops::RangeInclusive")
                                && fields.len() >= 2
                            {
                                let mut it = fields.iter();
                                let f0 = it.next().unwrap();
                                let f1 = it.next().unwrap();
                                let start = resolve_op_u64(tcx, typing_env, f0, &const_ints);
                                let end = resolve_op_u64(tcx, typing_env, f1, &const_ints);
                                if let (Some(s), Some(e)) = (start, end) {
                                    let count = if e >= s { e - s + 1 } else { 0 };
                                    ranges.insert(dest, Interval::exact(count));
                                }
                            }
                        } else if matches!(kind.as_ref(), AggregateKind::Array(_)) {
                            ranges.insert(dest, Interval::exact(fields.len() as u64));
                        }
                    }
                    _ => {}
                }
            }
        }

        let term = &bb_data.terminator;
        if let TerminatorKind::Call {
            func,
            args,
            destination,
            ..
        } = &term.kind
        {
            if let Some(fn_path) = call_func_def_path(tcx, func) {
                let dest = LocalId(destination.local.as_u32());
                if fn_path.ends_with("::into_iter") {
                    if let Some(arg0) = args.first() {
                        if let Some(arg_local) = operand_local(&arg0.node) {
                            if let Some(&r) = ranges.get(&arg_local) {
                                ranges.insert(dest, r);
                            }
                        }
                        // Also handle `[T; N]::into_iter` by inspecting the array type directly
                        let arg_ty = arg0.node.ty(body, tcx).peel_refs();
                        if let TyKind::Array(_, len_const) = arg_ty.kind() {
                            if !ty::TypeVisitableExt::has_param(len_const)
                                && !ty::TypeVisitableExt::has_escaping_bound_vars(len_const)
                            {
                                if let Some(n) = len_const.try_to_target_usize(tcx) {
                                    ranges.insert(dest, Interval::exact(n));
                                }
                            }
                        }
                    }
                } else if (fn_path == "core::ops::range::RangeInclusive::new"
                    || fn_path == "std::ops::RangeInclusive::new")
                    && args.len() == 2
                {
                    let start = resolve_op_u64(tcx, typing_env, &args[0].node, &const_ints);
                    let end = resolve_op_u64(tcx, typing_env, &args[1].node, &const_ints);
                    if let (Some(s), Some(e)) = (start, end) {
                        let count = if e >= s { e - s + 1 } else { 0 };
                        ranges.insert(dest, Interval::exact(count));
                    }
                }
            }
        }
    }

    ranges
}

fn resolve_op_u64<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    op: &Operand<'tcx>,
    const_ints: &FxHashMap<LocalId, u64>,
) -> Option<u64> {
    if let Some(v) = operand_const_u64(tcx, typing_env, op) {
        return Some(v);
    }
    operand_local(op).and_then(|l| const_ints.get(&l).copied())
}

fn call_func_def_path<'tcx>(tcx: TyCtxt<'tcx>, func: &Operand<'tcx>) -> Option<String> {
    if let Operand::Constant(c) = func {
        if let TyKind::FnDef(def_id, _) = c.const_.ty().kind() {
            return Some(tcx.def_path_str(*def_id));
        }
    }
    None
}

/// Detect natural loops driven by `Iterator::next(&mut range)` with a known trip count.
fn detect_counted_loops<'tcx>(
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
                if let StatementKind::Assign(assign) = &stmt.kind {
                    if let (place, Rvalue::Ref(_, _, target)) = &**assign {
                        if place.projection.is_empty()
                            && LocalId(place.local.as_u32()) == iter_arg
                            && (target.projection.is_empty()
                                || matches!(
                                    target.projection.as_slice(),
                                    [mir::ProjectionElem::Deref]
                                ))
                        {
                            return range_bounds.get(&LocalId(target.local.as_u32())).copied();
                        }
                    }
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
            if loop_set.insert(cur) {
                if let Some(ps) = preds.get(&cur) {
                    for &p in ps {
                        if !loop_set.contains(&p) {
                            worklist.push(p);
                        }
                    }
                }
            }
        }

        let mut body_blocks: Vec<BasicBlock> =
            loop_set.into_iter().filter(|&b| b != bb).collect();
        body_blocks.sort_by_key(|b| rpo_index.get(b).copied().unwrap_or(usize::MAX));

        result.push(DetectedLoop {
            header: bb,
            body_blocks,
            trip_count,
        });
    }

    result
}
