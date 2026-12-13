//! The symbolic counts of a body: the locals whose value or length bounds a capacity (the
//! argument of `with_capacity` or `reserve`, the slice of `extend_from_slice`) or the items of a
//! loop (the end of a range, the collection that an iterator walks), how each definition of
//! them derives its count, and where a loop over such an iterator starts and yields.

use super::MirBlockCall;
use crate::rustc_util::{
    call_fn_def_id, is_core_or_std_crate, is_plain_or_deref_place, is_stdlib_crate,
    operand_plain_local,
};
use heapguard_analysis::{LocalId, MiniOp, SymKind};
use heapguard_models::CollectionOp;
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_middle::mir::visit::{PlaceContext, Visitor};
use rustc_middle::mir::{
    self, AggregateKind, BasicBlock, Body, CastKind, InlineAsmOperand, Local, Location, Operand,
    Place, Rvalue, StatementKind, TerminatorKind, UnOp,
};
use rustc_middle::ty::{self, Ty, TyCtxt, TyKind};
use rustc_span::{Spanned, sym};

/// Standard methods whose result has the count of their receiver: its length, or a view of
/// all of it.
const SAME_COUNT_METHODS: &[&str] = &["len", "deref", "as_slice", "as_str"];

/// Standard methods whose result yields at most as many items as their receiver counts: the
/// iterators of a collection and the adapters that never add an item.
const AT_MOST_METHODS: &[&str] = &[
    "into_iter",
    "iter",
    "iter_mut",
    "keys",
    "values",
    "chars",
    "bytes",
    "char_indices",
    "rev",
    "enumerate",
    "copied",
    "cloned",
    "fuse",
    "peekable",
    "map",
    "filter",
    "filter_map",
    "take",
    "skip",
    "zip",
    "step_by",
    "inspect",
    "take_while",
    "skip_while",
    "map_while",
];

/// The uses of a `&mut iter` temporary that only `Iterator::next` takes: its definition and the
/// argument of the call.
const NEXT_BORROW_USES: u32 = 2;

/// How one definition gives its local a count.
#[derive(Debug, Clone, Copy)]
enum Derivation {
    /// From the count of another local.
    From(Local, SymKind),
    /// From no other count.
    Root,
}

/// A call of `Iterator::next` on a `&mut` borrow of a local made in the same block.
struct NextCall {
    block: BasicBlock,
    /// The `&mut` temporary passed to `next`.
    borrow: Local,
    /// The local that receives the `Option` of the item.
    item: Local,
    /// The block that runs when `next` returns.
    target: Option<BasicBlock>,
}

/// The symbolic counts of one body.
#[derive(Debug, Default)]
pub(super) struct SymbolicCounts {
    /// The locals whose definitions the interpreter follows, each with whether a definition
    /// that derives from no other count gives it a count of its own.
    tracked: FxHashMap<Local, bool>,
    /// The blocks that enter a loop over a tracked iterator, with the iterator.
    entries: FxHashMap<BasicBlock, Vec<LocalId>>,
    /// The first block of the `Some` arm of `next` on a tracked iterator, with the iterator.
    yields: FxHashMap<BasicBlock, LocalId>,
}

impl SymbolicCounts {
    /// The counts of `body`; none when no capacity of a collection call comes from a local.
    pub(super) fn compute<'tcx>(
        tcx: TyCtxt<'tcx>,
        body: &Body<'tcx>,
        block_calls: &FxHashMap<BasicBlock, MirBlockCall>,
    ) -> Self {
        let mut sinks = Vec::new();
        let mut has_capacity = false;
        for (&bb, call) in block_calls {
            let MirBlockCall::Collection { op, .. } = call else {
                continue;
            };
            let Some((arg_idx, is_capacity)) = count_arg(*op) else {
                continue;
            };
            if let TerminatorKind::Call { args, .. } = &body.basic_blocks[bb].terminator.kind
                && let Some(local) = args.get(arg_idx).and_then(|a| operand_plain_local(&a.node))
            {
                sinks.push(local);
                has_capacity |= is_capacity;
            }
        }
        if !has_capacity {
            return Self::default();
        }

        let scan = BodyScan::new(tcx, body);
        let mut uses = UseCounts(vec![0; body.local_decls.len()]);
        uses.visit_body(body);
        let only_for_next = |local: Local| uses.0[local.as_usize()] == NEXT_BORROW_USES;
        // The `&mut` borrow that each `next` takes, directly or through one reborrow
        // (`_a = &mut _it; _b = &mut (*_a); next(move _b)`).
        let next_borrow = |next: &NextCall| {
            let reborrowed = scan
                .reborrows
                .iter()
                .find(|&&(bb, reborrow, _)| bb == next.block && reborrow == next.borrow);
            match reborrowed {
                Some(&(_, reborrow, borrow)) => only_for_next(reborrow).then_some(borrow),
                None => Some(next.borrow),
            }
        };
        let mut excluded = scan.excluded;
        let mut loops = Vec::new();
        for &(bb, borrow, borrowed) in &scan.mut_borrows {
            let next = scan
                .next_calls
                .iter()
                .find(|next| next.block == bb && next_borrow(next) == Some(borrow));
            match next {
                Some(next) if only_for_next(borrow) => loops.push((borrowed, next)),
                _ => {
                    excluded.insert(borrowed);
                }
            }
        }

        let mut tracked = FxHashMap::default();
        sinks.extend(loops.iter().map(|&(iter, _)| iter));
        while let Some(local) = sinks.pop() {
            if excluded.contains(&local) || tracked.contains_key(&local) {
                continue;
            }
            tracked.insert(local, counts_by_itself(tcx, body.local_decls[local].ty));
            for derivation in scan.defs.get(&local).into_iter().flatten() {
                if let Derivation::From(src, _) = derivation {
                    sinks.push(*src);
                }
            }
        }

        let mut counts = Self {
            tracked,
            ..Self::default()
        };
        let preds = body.basic_blocks.predecessors();
        let dominators = body.basic_blocks.dominators();
        for (iter, next) in loops {
            if !counts.tracked.contains_key(&iter) {
                continue;
            }
            let iter_id = LocalId(iter.as_u32());
            for &pred in &preds[next.block] {
                if dominators.is_reachable(pred)
                    && !dominators.dominates(next.block, pred)
                    && !body.basic_blocks[pred].is_cleanup
                {
                    counts.entries.entry(pred).or_default().push(iter_id);
                }
            }
            if let Some(arm) = some_arm(tcx, body, next) {
                counts.yields.insert(arm, iter_id);
            }
        }
        counts
    }

    /// The operations that define the tracked parameters on entry.
    pub(super) fn param_ops(&self, body: &Body<'_>) -> impl Iterator<Item = MiniOp> + '_ {
        (1..=body.arg_count).filter_map(|idx| {
            let local = Local::from_usize(idx);
            self.tracked.get(&local).map(|&fresh| MiniOp::SymDef {
                local: LocalId(local.as_u32()),
                fresh,
            })
        })
    }

    /// The operation that marks the definition of `dest` by `rvalue`, when it is tracked.
    pub(super) fn assign_op<'tcx>(
        &self,
        tcx: TyCtxt<'tcx>,
        dest: Local,
        rvalue: &Rvalue<'tcx>,
    ) -> Option<MiniOp> {
        let &fresh = self.tracked.get(&dest)?;
        Some(def_op(dest, fresh, rvalue_derivation(tcx, rvalue)))
    }

    /// The operation that marks the definition of `dest` by a call, when it is tracked.
    pub(super) fn call_op<'tcx>(
        &self,
        tcx: TyCtxt<'tcx>,
        dest: Local,
        func: &Operand<'tcx>,
        args: &[Spanned<Operand<'tcx>>],
    ) -> Option<MiniOp> {
        let &fresh = self.tracked.get(&dest)?;
        Some(def_op(dest, fresh, call_derivation(tcx, func, args)))
    }

    /// The iterators whose loops `bb` enters.
    pub(super) fn entries(&self, bb: BasicBlock) -> &[LocalId] {
        self.entries.get(&bb).map_or(&[], Vec::as_slice)
    }

    /// The iterator whose `next` yielded an item when `bb` starts.
    pub(super) fn yielded(&self, bb: BasicBlock) -> Option<LocalId> {
        self.yields.get(&bb).copied()
    }
}

/// The definitions, the writes and the `&mut` borrows of the locals of a body.
struct BodyScan {
    /// How each definition of a local derives its count.
    defs: FxHashMap<Local, Vec<Derivation>>,
    /// The locals that a write the interpreter does not follow may change.
    excluded: FxHashSet<Local>,
    /// The `&mut` borrows of locals: the block, the borrow and the borrowed local.
    mut_borrows: Vec<(BasicBlock, Local, Local)>,
    /// The `&mut` reborrows `_b = &mut (*_a)`: the block, `_b` and `_a`.
    reborrows: Vec<(BasicBlock, Local, Local)>,
    /// The calls of `Iterator::next` on a borrow made in their block.
    next_calls: Vec<NextCall>,
}

impl BodyScan {
    fn new<'tcx>(tcx: TyCtxt<'tcx>, body: &Body<'tcx>) -> Self {
        let mut scan = Self {
            defs: FxHashMap::default(),
            excluded: FxHashSet::default(),
            mut_borrows: Vec::new(),
            reborrows: Vec::new(),
            next_calls: Vec::new(),
        };
        // A cleanup block leads to `resume`: what it writes never reaches the normal path.
        for (bb, data) in body.basic_blocks.iter_enumerated() {
            if data.is_cleanup {
                continue;
            }
            for stmt in &data.statements {
                match &stmt.kind {
                    StatementKind::Assign(assign) => {
                        let (place, rvalue) = &**assign;
                        scan.define(place, || rvalue_derivation(tcx, rvalue));
                        match rvalue {
                            Rvalue::Ref(_, kind, borrowed) if kind.mutability().is_mut() => {
                                if writes_local(borrowed) {
                                    scan.mut_borrows.push((bb, place.local, borrowed.local));
                                } else if borrowed.projection.as_slice()
                                    == [mir::ProjectionElem::Deref]
                                {
                                    scan.reborrows.push((bb, place.local, borrowed.local));
                                }
                            }
                            Rvalue::RawPtr(_, borrowed) if writes_local(borrowed) => {
                                scan.excluded.insert(borrowed.local);
                            }
                            _ => {}
                        }
                    }
                    StatementKind::SetDiscriminant { place, .. } if writes_local(place) => {
                        scan.excluded.insert(place.local);
                    }
                    _ => {}
                }
            }
            match &data.terminator.kind {
                TerminatorKind::Call {
                    func,
                    args,
                    destination,
                    target,
                    ..
                } => {
                    scan.define(destination, || call_derivation(tcx, func, args));
                    if is_iterator_next(tcx, func)
                        && destination.projection.is_empty()
                        && let Some(borrow) =
                            args.first().and_then(|a| operand_plain_local(&a.node))
                    {
                        scan.next_calls.push(NextCall {
                            block: bb,
                            borrow,
                            item: destination.local,
                            target: *target,
                        });
                    }
                }
                TerminatorKind::InlineAsm { operands, .. } => {
                    for operand in operands {
                        if let InlineAsmOperand::Out {
                            place: Some(place), ..
                        }
                        | InlineAsmOperand::InOut {
                            out_place: Some(place),
                            ..
                        } = operand
                        {
                            scan.excluded.insert(place.local);
                        }
                    }
                }
                TerminatorKind::Yield { resume_arg, .. } => {
                    scan.excluded.insert(resume_arg.local);
                }
                _ => {}
            }
        }
        scan
    }

    /// A write of `place`: a definition of a plain local, or a change of a local's own memory.
    fn define(&mut self, place: &Place<'_>, derivation: impl FnOnce() -> Derivation) {
        if place.projection.is_empty() {
            self.defs.entry(place.local).or_default().push(derivation());
        } else if writes_local(place) {
            self.excluded.insert(place.local);
        }
    }
}

/// The number of uses of each local (definitions included, storage markers and debug
/// information left out).
struct UseCounts(Vec<u32>);

impl Visitor<'_> for UseCounts {
    fn visit_local(&mut self, local: Local, context: PlaceContext, _location: Location) {
        if !matches!(context, PlaceContext::NonUse(_)) {
            self.0[local.as_usize()] += 1;
        }
    }
}

/// The argument of a collection operation that carries its count, and whether the count is a
/// capacity (`with_capacity`, `reserve`) rather than the length of a bulk push.
const fn count_arg(op: CollectionOp) -> Option<(usize, bool)> {
    match op {
        CollectionOp::VecWithCapacity
        | CollectionOp::StringWithCapacity
        | CollectionOp::VecDequeWithCapacity
        | CollectionOp::HashMapWithCapacity => Some((0, true)),
        CollectionOp::VecReserve | CollectionOp::StringReserve | CollectionOp::HashMapReserve => {
            Some((1, true))
        }
        CollectionOp::VecExtendFromSlice | CollectionOp::StringPushStr => Some((1, false)),
        _ => None,
    }
}

/// A write through `place` changes the memory of its local itself, not memory behind a
/// pointer that the local holds.
fn writes_local(place: &Place<'_>) -> bool {
    place.projection.first() != Some(&mir::ProjectionElem::Deref)
}

const fn def_op(dest: Local, fresh: bool, derivation: Derivation) -> MiniOp {
    let dest = LocalId(dest.as_u32());
    match derivation {
        Derivation::From(src, kind) => MiniOp::SymDerive {
            dest,
            src: LocalId(src.as_u32()),
            kind,
        },
        Derivation::Root => MiniOp::SymDef { local: dest, fresh },
    }
}

/// The local whose count a read of the operand has: a copy of the local, or of what it refers
/// to (`*row` of a `&&[T]` is the same slice).
fn operand_count_local(op: &Operand<'_>) -> Option<Local> {
    match op {
        Operand::Copy(place) | Operand::Move(place) if is_plain_or_deref_place(place) => {
            Some(place.local)
        }
        _ => None,
    }
}

fn rvalue_derivation<'tcx>(tcx: TyCtxt<'tcx>, rvalue: &Rvalue<'tcx>) -> Derivation {
    let same = |op: &Operand<'_>| {
        operand_count_local(op).map_or(Derivation::Root, |src| Derivation::From(src, SymKind::Same))
    };
    match rvalue {
        Rvalue::Use(op, _)
        | Rvalue::UnaryOp(UnOp::PtrMetadata, op)
        | Rvalue::Cast(
            CastKind::PointerCoercion(ty::adjustment::PointerCoercion::Unsize, _),
            op,
            _,
        ) => same(op),
        Rvalue::Ref(_, _, place) | Rvalue::CopyForDeref(place)
            if is_plain_or_deref_place(place) =>
        {
            Derivation::From(place.local, SymKind::Same)
        }
        Rvalue::Aggregate(kind, fields) => match kind.as_ref() {
            AggregateKind::Adt(adt_id, ..)
                if fields.len() == 2
                    && is_core_or_std_crate(tcx, *adt_id)
                    && tcx
                        .opt_item_name(*adt_id)
                        .is_some_and(|n| n.as_str() == "Range") =>
            {
                // `start..end` yields `end - start` items, at most `end`.
                fields
                    .raw
                    .last()
                    .and_then(operand_plain_local)
                    .map_or(Derivation::Root, |end| {
                        Derivation::From(end, SymKind::AtMost)
                    })
            }
            _ => Derivation::Root,
        },
        _ => Derivation::Root,
    }
}

fn call_derivation<'tcx>(
    tcx: TyCtxt<'tcx>,
    func: &Operand<'tcx>,
    args: &[Spanned<Operand<'tcx>>],
) -> Derivation {
    let Some(callee) = call_fn_def_id(func).filter(|&did| is_stdlib_crate(tcx, did)) else {
        return Derivation::Root;
    };
    let Some(receiver) = args.first().and_then(|a| operand_count_local(&a.node)) else {
        return Derivation::Root;
    };
    let name = tcx.item_name(callee);
    if SAME_COUNT_METHODS.contains(&name.as_str()) {
        Derivation::From(receiver, SymKind::Same)
    } else if AT_MOST_METHODS.contains(&name.as_str()) {
        Derivation::From(receiver, SymKind::AtMost)
    } else {
        Derivation::Root
    }
}

fn is_iterator_next<'tcx>(tcx: TyCtxt<'tcx>, func: &Operand<'tcx>) -> bool {
    call_fn_def_id(func)
        .is_some_and(|did| is_stdlib_crate(tcx, did) && tcx.item_name(did) == sym::next)
}

/// A definition of a local of this type that derives from no other count gives it a count of
/// its own: an integer keeps its value, and a collection that no `&mut` reaches keeps its
/// length, until the next definition.
fn counts_by_itself<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    match ty.kind() {
        TyKind::Int(_) | TyKind::Uint(_) => true,
        // A `&mut` to a slice may change its elements but never its length.
        TyKind::Ref(_, inner, ty::Mutability::Mut) => {
            matches!(
                inner.kind(),
                TyKind::Slice(_) | TyKind::Str | TyKind::Array(..)
            )
        }
        _ => has_stable_len(tcx, ty),
    }
}

/// A slice, a string, an array or a standard collection, owned or behind shared references.
fn has_stable_len<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    match ty.kind() {
        TyKind::Ref(_, inner, ty::Mutability::Not) => has_stable_len(tcx, *inner),
        TyKind::Slice(_) | TyKind::Str | TyKind::Array(..) => true,
        TyKind::Adt(adt, _) => tcx.get_diagnostic_name(adt.did()).is_some_and(|name| {
            matches!(
                name.as_str(),
                "Vec" | "VecDeque" | "String" | "HashMap" | "HashSet" | "BTreeMap" | "BTreeSet"
            )
        }),
        _ => false,
    }
}

/// The first block of the `Some` arm of `next`: the call returns into a block that switches on
/// the discriminant of the item, and the arm has no other predecessor.
fn some_arm<'tcx>(tcx: TyCtxt<'tcx>, body: &Body<'tcx>, next: &NextCall) -> Option<BasicBlock> {
    let switch_bb = next.target?;
    let preds = body.basic_blocks.predecessors();
    if preds[switch_bb].as_slice() != [next.block] {
        return None;
    }
    let data = &body.basic_blocks[switch_bb];
    let TerminatorKind::SwitchInt { discr, targets } = &data.terminator.kind else {
        return None;
    };
    let discr_local = operand_plain_local(discr)?;
    let mut reads_item = false;
    for stmt in &data.statements {
        if let StatementKind::Assign(assign) = &stmt.kind {
            let (place, rvalue) = &**assign;
            if place.local == next.item {
                return None;
            }
            if place.local == discr_local {
                reads_item = place.projection.is_empty()
                    && matches!(rvalue, Rvalue::Discriminant(item)
                        if item.local == next.item && item.projection.is_empty());
            }
        }
    }
    if !reads_item {
        return None;
    }
    let item_ty = body.local_decls[next.item].ty;
    let TyKind::Adt(adt, _) = item_ty.kind() else {
        return None;
    };
    if !tcx.is_diagnostic_item(sym::Option, adt.did()) {
        return None;
    }
    let (some_idx, _) = adt
        .variants()
        .iter_enumerated()
        .find(|(_, variant)| variant.name == sym::Some)?;
    let some = item_ty.discriminant_for_variant(tcx, some_idx)?.val;
    let arm = targets.target_for_value(some);
    (preds[arm].as_slice() == [switch_bb]).then_some(arm)
}
