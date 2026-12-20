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
//! The paths follow the variant that a local holds into a `match` on it, and into the `?` of it
//! (`Try::branch`): a switch on the variant of a local takes only the arm of the variant that it
//! holds. So a call whose result a local holds as `Err` until a `match` re-wraps it on its `Err`
//! arm is cold, as in `serde_json`: `let value = match peek { .. _ =>
//! Err(self.peek_invalid_type(..)) }; match value { Ok(value) => Ok(value), Err(err) =>
//! Err(self.fix_position(err)) }`. The paths follow no local that a mutable borrow or a raw
//! pointer of the whole local exposes: a write through the pointer changes its value under
//! another name.
//!
//! The crates of the workspace can mark more paths cold: in their bodies a call that only a
//! `core::hint::cold_path()` reaches is cold, and so is a call of one of their `#[cold]` functions
//! (`MirExtractor::honors_cold_hints`). The hints of the dependencies and of the standard library
//! are not: they weigh branches for the optimizer, not failures. hashbrown's `#[cold]`
//! `reserve_rehash` grows every hash table, and `likely(len <= 20)` in the stable sort sends every
//! slice longer than 20 elements to the branch that allocates the sort's buffer, both on the path
//! that succeeds.

use crate::rustc_util::{SysrootCrate, normal_predecessors, operand_plain_local};
use heapguard_analysis::{CallGraph, NodeId};
use rustc_abi::VariantIdx;
use rustc_attr_ir::LangItem;
use rustc_hash::FxHashMap;
use rustc_hir::def_id::{DefId, LocalDefId};
use rustc_middle::mir::{
    self, AggregateKind, BasicBlock, BasicBlockData, Body, BorrowKind, InlineAsmOperand, Operand,
    Place, Rvalue, StatementKind, SwitchTargets, TerminatorKind,
};
use rustc_middle::ty::{self, TyCtxt, TyKind};
use rustc_span::{Spanned, Symbol, sym};

/// Maximum explicit switch target count scanned linearly when looking up a variant discriminant
/// in [`Paths::cold_arm`]; larger switches index their targets in an [`FxHashMap`] so large enums
/// stay linear in variant count rather than quadratic.
const LINEAR_SWITCH_TARGETS_LIMIT: usize = 8;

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
    /// Every path is cold when `local` holds `variant` here: a switch on the variant of `local`
    /// follows only the arm of that variant, the one arm that is cold.
    ColdIf {
        local: mir::Local,
        variant: VariantIdx,
    },
    /// Every path diverges or returns `Err`.
    Cold,
}

impl Exit {
    /// Greatest lower bound across control-flow branches: a point is cold only if every normal
    /// path from it is cold.
    fn meet(self, other: Self) -> Self {
        match (self, other) {
            (Self::Cold, x) | (x, Self::Cold) => x,
            (a, b) if a == b => a,
            _ => Self::Hot,
        }
    }
}

/// The blocks whose terminator is a cold call, by block index; with `cold_hints`, the branches
/// that a `core::hint::cold_path()` of the body marks are cold too.
#[must_use]
pub fn cold_call_blocks<'tcx>(tcx: TyCtxt<'tcx>, body: &Body<'tcx>, cold_hints: bool) -> Vec<bool> {
    let paths = Paths {
        tcx,
        body,
        exposed: exposed_locals(body),
    };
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
            let mut state = paths.before_terminator(data, &entry);
            for stmt in data.statements.iter().rev() {
                state = paths.before_statement(&stmt.kind, state);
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
                    || paths.before_terminator(data, &entry) == Exit::Cold)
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

/// The paths of a body from each program point to its exits.
struct Paths<'a, 'tcx> {
    tcx: TyCtxt<'tcx>,
    body: &'a Body<'tcx>,
    /// The locals that a pointer may change under another name, by local
    /// ([`exposed_locals`]): the paths follow the value of none of them.
    exposed: Vec<bool>,
}

impl<'tcx> Paths<'_, 'tcx> {
    /// `Exit::PendingReturn(local)`, unless a pointer may change the value of `local`.
    fn pending_return(&self, local: mir::Local) -> Exit {
        if self.exposed[local.as_usize()] {
            Exit::Hot
        } else {
            Exit::PendingReturn(local)
        }
    }

    /// `Exit::ColdIf` `local` holds `variant`, unless a pointer may change the value of `local`.
    fn cold_if(&self, local: mir::Local, variant: VariantIdx) -> Exit {
        if self.exposed[local.as_usize()] {
            Exit::Hot
        } else {
            Exit::ColdIf { local, variant }
        }
    }

    /// The exit state before the terminator of `data` runs, from the entry states of its normal
    /// successors.
    fn before_terminator(&self, data: &BasicBlockData<'tcx>, entry: &[Exit]) -> Exit {
        let at = |bb: &BasicBlock| entry[bb.as_usize()];
        match &data.terminator.kind {
            TerminatorKind::Return => self.pending_return(mir::RETURN_PLACE),
            TerminatorKind::Unreachable
            | TerminatorKind::UnwindResume
            | TerminatorKind::UnwindTerminate(_) => Exit::Cold,
            TerminatorKind::Goto { target, .. }
            | TerminatorKind::Drop { target, .. }
            | TerminatorKind::Assert { target, .. } => at(target),
            TerminatorKind::FalseEdge { real_target, .. }
            | TerminatorKind::FalseUnwind { real_target, .. } => at(real_target),
            TerminatorKind::SwitchInt { discr, targets } => {
                let every_arm = targets
                    .all_targets()
                    .iter()
                    .map(at)
                    .fold(Exit::Cold, Exit::meet);
                if every_arm != Exit::Hot {
                    return every_arm;
                }
                switched_local(data, discr)
                    .map_or(Exit::Hot, |local| self.cold_arm(local, targets, entry))
            }
            TerminatorKind::Call {
                func,
                args,
                destination,
                target,
                ..
            } => {
                // A call that never returns (a panic) ends the path.
                let Some(target) = target else {
                    return Exit::Cold;
                };
                match at(target) {
                    Exit::PendingReturn(watched) if is_local_place(destination, watched) => {
                        // `?` returns the residual: the error of the callee, converted.
                        if self.calls_lang_item(func, LangItem::TryTraitFromResidual) {
                            Exit::Cold
                        } else {
                            Exit::Hot
                        }
                    }
                    Exit::ColdIf { local, variant } if is_local_place(destination, local) => {
                        self.before_call_into(func, args, local, variant)
                    }
                    after => after,
                }
            }
            TerminatorKind::InlineAsm { targets, .. } => {
                targets.iter().map(at).fold(Exit::Cold, Exit::meet)
            }
            TerminatorKind::TailCall { .. }
            | TerminatorKind::Yield { .. }
            | TerminatorKind::CoroutineDrop => Exit::Hot,
        }
    }

    /// The state before a switch on the variant of `local` whose arms are not all cold: cold if
    /// `local` holds the one variant whose arm is cold, else hot.
    fn cold_arm(&self, local: mir::Local, targets: &SwitchTargets, entry: &[Exit]) -> Exit {
        if self.exposed[local.as_usize()] {
            return Exit::Hot;
        }
        let TyKind::Adt(adt, _) = self.body.local_decls[local].ty.kind() else {
            return Exit::Hot;
        };
        if !adt.is_enum() {
            return Exit::Hot;
        }

        let otherwise = targets.otherwise();
        match entry[otherwise.as_usize()] {
            Exit::Cold => self.cold_arm_with_cold_otherwise(*adt, local, targets, entry),
            Exit::ColdIf {
                local: l,
                variant: otherwise_variant,
            } if l == local => {
                self.cold_arm_explicit(*adt, local, targets, entry, Some(otherwise_variant))
            }
            _ => self.cold_arm_explicit(*adt, local, targets, entry, None),
        }
    }

    /// [`Self::cold_arm`] when the switch's `otherwise` arm is `Exit::Cold`.
    fn cold_arm_with_cold_otherwise(
        &self,
        adt: ty::AdtDef<'tcx>,
        local: mir::Local,
        targets: &SwitchTargets,
        entry: &[Exit],
    ) -> Exit {
        let explicit_len = targets.iter().len();
        // Each explicit switch target matches at most one variant; if at least two variants fall
        // into the cold `otherwise` arm, the switch has more than one cold variant.
        if adt.variants().len() >= explicit_len.saturating_add(2) {
            return Exit::Hot;
        }
        let otherwise = targets.otherwise();
        let target_map: Option<FxHashMap<u128, BasicBlock>> =
            (explicit_len > LINEAR_SWITCH_TARGETS_LIMIT).then(|| targets.iter().collect());
        let mut cold = None;
        for (variant, discr) in adt.discriminants(self.tcx) {
            let target = match &target_map {
                Some(map) => map.get(&discr.val).copied().unwrap_or(otherwise),
                None => targets.target_for_value(discr.val),
            };
            let arm = entry[target.as_usize()];
            if arm == Exit::Cold || arm == (Exit::ColdIf { local, variant }) {
                if cold.is_some() {
                    return Exit::Hot;
                }
                cold = Some(variant);
            }
        }
        cold.map_or(Exit::Hot, |variant| self.cold_if(local, variant))
    }

    /// [`Self::cold_arm`] when `otherwise` is either hot (no `otherwise_variant`) or cold only
    /// for one `otherwise_variant`: scans only the explicit arms whose target is cold or
    /// `ColdIf` on `local`, avoiding discriminant evaluation on switches with no cold arm.
    fn cold_arm_explicit(
        &self,
        adt: ty::AdtDef<'tcx>,
        local: mir::Local,
        targets: &SwitchTargets,
        entry: &[Exit],
        otherwise_variant: Option<VariantIdx>,
    ) -> Exit {
        let otherwise_discr =
            otherwise_variant.map(|v| adt.discriminant_for_variant(self.tcx, v).val);
        let mut otherwise_overridden = false;
        let mut cold: Option<VariantIdx> = None;

        for (val, target) in targets.iter() {
            if otherwise_discr == Some(val) {
                otherwise_overridden = true;
            }
            let matched = match entry[target.as_usize()] {
                Exit::Cold => variant_for_discriminant(self.tcx, adt, val),
                Exit::ColdIf { local: l, variant }
                    if l == local && adt.discriminant_for_variant(self.tcx, variant).val == val =>
                {
                    Some(variant)
                }
                _ => None,
            };
            if let Some(variant) = matched {
                if cold.is_some() {
                    return Exit::Hot;
                }
                cold = Some(variant);
            }
        }

        if let Some(variant) = otherwise_variant
            && !otherwise_overridden
        {
            if cold.is_some() {
                return Exit::Hot;
            }
            cold = Some(variant);
        }

        cold.map_or(Exit::Hot, |variant| self.cold_if(local, variant))
    }

    /// The state before a call that writes `local`, after which every path is cold when `local`
    /// holds `variant`. `?` writes the residual variant (`Err`, `None`, `Break`) with
    /// `FromResidual::from_residual`, and `Try::branch` breaks when the value it takes holds it.
    fn before_call_into(
        &self,
        func: &Operand<'tcx>,
        args: &[Spanned<Operand<'tcx>>],
        local: mir::Local,
        variant: VariantIdx,
    ) -> Exit {
        if self.residual_variant(local) != Some(variant) {
            return Exit::Hot;
        }
        if self.calls_lang_item(func, LangItem::TryTraitFromResidual) {
            return Exit::Cold;
        }
        if self.calls_lang_item(func, LangItem::TryTraitBranch)
            && let [arg] = args
            && let Some(src) = operand_plain_local(&arg.node)
            && let Some(residual) = self.residual_variant(src)
        {
            return self.cold_if(src, residual);
        }
        Exit::Hot
    }

    /// The variant of the value of `local` that `?` returns: `Err` of a `Result`, `None` of an
    /// `Option`, `Break` of a `ControlFlow`.
    fn residual_variant(&self, local: mir::Local) -> Option<VariantIdx> {
        let TyKind::Adt(adt, _) = self.body.local_decls[local].ty.kind() else {
            return None;
        };
        adt.variants()
            .iter_enumerated()
            .find(|(_, variant)| {
                [
                    LangItem::ResultErr,
                    LangItem::OptionNone,
                    LangItem::ControlFlowBreak,
                ]
                .into_iter()
                .any(|item| self.tcx.is_lang_item(variant.def_id, item))
            })
            .map(|(index, _)| index)
    }

    /// Whether `func` is the function of the lang item `item`.
    fn calls_lang_item(&self, func: &Operand<'tcx>, item: LangItem) -> bool {
        matches!(
            func.ty(self.body, self.tcx).kind(),
            TyKind::FnDef(def_id, _) if self.tcx.is_lang_item(*def_id, item)
        )
    }

    /// The exit state before the statement `kind` runs, from the state `after` it.
    fn before_statement(&self, kind: &StatementKind<'tcx>, after: Exit) -> Exit {
        match after {
            Exit::PendingReturn(watched) => self.before_statement_returning(kind, watched, after),
            Exit::ColdIf { local, variant } => match kind {
                StatementKind::Assign(assign) if assign.0.local == local => {
                    let (place, rvalue) = &**assign;
                    if !place.projection.is_empty() {
                        // A field of the value; its variant stays.
                        return after;
                    }
                    match rvalue {
                        Rvalue::Aggregate(aggregate, _) => match **aggregate {
                            AggregateKind::Adt(_, written, ..) if written == variant => Exit::Cold,
                            _ => Exit::Hot,
                        },
                        Rvalue::Use(Operand::Copy(src) | Operand::Move(src), _)
                            if src.projection.is_empty() =>
                        {
                            self.cold_if(src.local, variant)
                        }
                        _ => Exit::Hot,
                    }
                }
                StatementKind::SetDiscriminant {
                    place,
                    variant_index,
                } if is_local_place(place, local) => {
                    if *variant_index == variant {
                        Exit::Cold
                    } else {
                        Exit::Hot
                    }
                }
                _ => after,
            },
            Exit::Hot | Exit::Cold => after,
        }
    }

    /// The exit state before the statement `kind` runs, when every path after it returns the
    /// value of `watched` (`after`).
    fn before_statement_returning(
        &self,
        kind: &StatementKind<'tcx>,
        watched: mir::Local,
        after: Exit,
    ) -> Exit {
        let tcx = self.tcx;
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
                        self.pending_return(src.local)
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
                                // A future completes with the value it wraps: an error when it
                                // is `Err`.
                                self.pending_return(src.local)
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
            } if is_local_place(place, watched) => match self.body.local_decls[watched].ty.kind() {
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
}

/// The locals that a pointer may change under another name, by local: those that a mutable
/// borrow or a raw pointer of the whole local exposes, and those that inline assembly writes. A
/// borrow of a field cannot change the variant of an enum; a shared borrow, its value.
fn exposed_locals(body: &Body<'_>) -> Vec<bool> {
    let mut exposed = vec![false; body.local_decls.len()];
    for data in body.basic_blocks.iter() {
        for stmt in &data.statements {
            if let StatementKind::Assign(assign) = &stmt.kind
                && let Rvalue::Ref(_, BorrowKind::Mut { .. }, place) | Rvalue::RawPtr(_, place) =
                    &assign.1
                && place.projection.is_empty()
            {
                exposed[place.local.as_usize()] = true;
            }
        }
        if let TerminatorKind::InlineAsm { operands, .. } = &data.terminator.kind {
            for operand in operands {
                if let InlineAsmOperand::Out {
                    place: Some(place), ..
                }
                | InlineAsmOperand::InOut {
                    out_place: Some(place),
                    ..
                } = operand
                {
                    exposed[place.local.as_usize()] = true;
                }
            }
        }
    }
    exposed
}

/// The local whose variant the switch on `discr` that ends `data` reads: `_d =
/// discriminant(local)` in the block, with no write of `local` between it and the switch.
fn switched_local(data: &BasicBlockData<'_>, discr: &Operand<'_>) -> Option<mir::Local> {
    let read = operand_plain_local(discr)?;
    let statements = &data.statements;
    let at = statements.iter().rposition(
        |stmt| matches!(&stmt.kind, StatementKind::Assign(assign) if assign.0.local == read),
    )?;
    let StatementKind::Assign(assign) = &statements[at].kind else {
        return None;
    };
    let (dest, Rvalue::Discriminant(place)) = &**assign else {
        return None;
    };
    let local = place.local;
    (dest.projection.is_empty()
        && place.projection.is_empty()
        && !statements[at + 1..]
            .iter()
            .any(|stmt| writes_local(&stmt.kind, local)))
    .then_some(local)
}

/// Whether the statement `kind` writes the whole local `local` or its variant.
fn writes_local(kind: &StatementKind<'_>, local: mir::Local) -> bool {
    match kind {
        StatementKind::Assign(assign) => assign.0.local == local,
        StatementKind::SetDiscriminant { place, .. } => place.local == local,
        _ => false,
    }
}

fn is_local_place(place: &Place<'_>, local: mir::Local) -> bool {
    place.local == local && place.projection.is_empty()
}

fn is_result_err(tcx: TyCtxt<'_>, adt: DefId, variant: Symbol) -> bool {
    variant == sym::Err && tcx.is_diagnostic_item(sym::Result, adt)
}

/// The variant of enum `adt` whose discriminant equals `val`, checking the sequential index first
/// so enums without explicit discriminants resolve in O(1).
fn variant_for_discriminant<'tcx>(
    tcx: TyCtxt<'tcx>,
    adt: ty::AdtDef<'tcx>,
    val: u128,
) -> Option<VariantIdx> {
    if let Ok(idx) = usize::try_from(val)
        && idx < adt.variants().len()
    {
        let candidate = VariantIdx::from_usize(idx);
        if adt.discriminant_for_variant(tcx, candidate).val == val {
            return Some(candidate);
        }
    }
    adt.discriminants(tcx)
        .find(|(_, discr)| discr.val == val)
        .map(|(variant, _)| variant)
}
