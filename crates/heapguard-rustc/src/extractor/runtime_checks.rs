//! The runtime checks of the compiler: the `Assert` terminators of the MIR, which panic when they
//! fail (a bounds check, an overflow when the profile checks it, a division or a remainder by
//! zero, a misaligned or null pointer). The resume checks of a coroutine (`async fn` resumed after
//! completion) fire only when an executor breaks the contract of `Future`, so they are no panic of
//! the function. A check whose condition folds to its expected value cannot fail (`a / 2`,
//! `[0u8; 4][2]`, which the MIR of an unoptimized build keeps). The standard library inherits the
//! overflow checks of the crate that runs its code (`#[rustc_inherit_overflow_checks]` on
//! `<u32 as Add>::add`, `pow`), so its overflow checks fail only when the profile of the analyzed
//! crate checks overflow; the MIR of another crate has an overflow check only when its own profile
//! does.

use crate::rustc_util::{SysrootCrate, call_fn_def_id};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::{
    AssertKind, BinOp, Body, ConstOperand, Local, Operand, Rvalue, StatementKind, TerminatorKind,
    UnOp,
};
use rustc_middle::ty::{TyCtxt, TyKind, TypingEnv};
use std::cmp::Ordering;

/// The locals through which [`constant_bool`] follows a condition: the comparison that the MIR
/// builds for a check, and its negation.
const MAX_FOLD_DEPTH: usize = 4;

/// Whether the check of `body` of `cond` against `expected`, with the message `msg`, may fail.
pub(super) fn check_may_fail<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &Body<'tcx>,
    cond: &Operand<'tcx>,
    expected: bool,
    msg: &AssertKind<Operand<'tcx>>,
) -> bool {
    if matches!(
        msg,
        AssertKind::ResumedAfterReturn(_)
            | AssertKind::ResumedAfterPanic(_)
            | AssertKind::ResumedAfterDrop(_)
    ) {
        return false;
    }
    let overflow = matches!(msg, AssertKind::Overflow(..) | AssertKind::OverflowNeg(_));
    if overflow
        && !tcx.sess.overflow_checks()
        && SysrootCrate::of(tcx, body.source.def_id().krate).is_some()
    {
        return false;
    }
    constant_bool(tcx, typing_env, body, cond, 0) != Some(expected)
}

/// Whether the body of `def_id`, a function that the walk does not enter (a pure function of
/// `core`), has a runtime check that may fail: `<u32 as Add>::add`, `<[T]>::swap`,
/// `<usize as SliceIndex<[T]>>::index`. Only its own checks: not those of the functions that it
/// calls.
pub(super) fn body_check_may_fail(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    if matches!(tcx.def_kind(def_id), DefKind::Ctor(..)) || !tcx.is_mir_available(def_id) {
        return false;
    }
    let body = tcx.optimized_mir(def_id);
    let typing_env = TypingEnv::codegen(tcx, def_id);
    body.basic_blocks
        .iter()
        .any(|data| match &data.terminator.kind {
            TerminatorKind::Assert {
                cond,
                expected,
                msg,
                ..
            } => check_may_fail(tcx, typing_env, body, cond, *expected, msg),
            // `pow` checks its overflow through `intrinsics::overflow_checks()` and the helpers of
            // `overflow_panic`, which panic when the profile checks overflow.
            TerminatorKind::Call { func, .. } => {
                tcx.sess.overflow_checks()
                    && call_fn_def_id(func).is_some_and(|callee| in_overflow_panic(tcx, callee))
            }
            _ => false,
        })
}

/// Whether the module `core::num::imp::overflow_panic` of the panics of an overflowing integer
/// operation holds `def_id`.
fn in_overflow_panic(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    tcx.opt_parent(def_id)
        .and_then(|module| tcx.opt_item_name(module))
        .is_some_and(|name| name.as_str() == "overflow_panic")
}

/// The value of the condition `op` when it folds: a constant, its negation, or the comparison of
/// two integer constants, through the locals that one statement each sets.
fn constant_bool<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    body: &Body<'tcx>,
    op: &Operand<'tcx>,
    depth: usize,
) -> Option<bool> {
    let local = match op {
        Operand::Constant(constant) => return constant.const_.try_eval_bool(tcx, typing_env),
        Operand::Copy(place) | Operand::Move(place)
            if place.projection.is_empty() && depth < MAX_FOLD_DEPTH =>
        {
            place.local
        }
        _ => return None,
    };
    match single_assignment(body, local)? {
        Rvalue::Use(inner, _) => constant_bool(tcx, typing_env, body, inner, depth + 1),
        Rvalue::UnaryOp(UnOp::Not, inner) => {
            constant_bool(tcx, typing_env, body, inner, depth + 1).map(|value| !value)
        }
        Rvalue::BinaryOp(op, operands) => {
            let a = constant_operand(body, &operands.0, depth + 1)?;
            let b = constant_operand(body, &operands.1, depth + 1)?;
            let order = compare_constants(tcx, typing_env, a, b)?;
            match op {
                BinOp::Eq => Some(order.is_eq()),
                BinOp::Ne => Some(order.is_ne()),
                BinOp::Lt => Some(order.is_lt()),
                BinOp::Le => Some(order.is_le()),
                BinOp::Gt => Some(order.is_gt()),
                BinOp::Ge => Some(order.is_ge()),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The constant of `op`: a constant, or a local that one statement sets to one (the index of
/// `a[2]`).
fn constant_operand<'a, 'tcx>(
    body: &'a Body<'tcx>,
    op: &'a Operand<'tcx>,
    depth: usize,
) -> Option<&'a ConstOperand<'tcx>> {
    match op {
        Operand::Constant(constant) => Some(constant),
        Operand::Copy(place) | Operand::Move(place)
            if place.projection.is_empty() && depth < MAX_FOLD_DEPTH =>
        {
            match single_assignment(body, place.local)? {
                Rvalue::Use(inner, _) => constant_operand(body, inner, depth + 1),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The order of the integer constants `a` and `b`, of one type.
fn compare_constants<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    a: &ConstOperand<'tcx>,
    b: &ConstOperand<'tcx>,
) -> Option<Ordering> {
    let signed = matches!(a.const_.ty().kind(), TyKind::Int(_));
    let a = a.const_.try_eval_scalar_int(tcx, typing_env)?;
    let b = b.const_.try_eval_scalar_int(tcx, typing_env)?;
    if signed {
        Some(a.to_int(a.size()).cmp(&b.to_int(b.size())))
    } else {
        Some(a.to_bits(a.size()).cmp(&b.to_bits(b.size())))
    }
}

/// The right-hand side of the one statement of `body` that sets `local`, when it sets it as a
/// whole and no other statement sets it or a part of it.
pub(super) fn single_assignment<'a, 'tcx>(
    body: &'a Body<'tcx>,
    local: Local,
) -> Option<&'a Rvalue<'tcx>> {
    let mut assigned = body
        .basic_blocks
        .iter()
        .flat_map(|data| &data.statements)
        .filter_map(|stmt| match &stmt.kind {
            StatementKind::Assign(assign) if assign.0.local == local => Some(&**assign),
            _ => None,
        });
    match (assigned.next(), assigned.next()) {
        (Some((place, rvalue)), None) if place.projection.is_empty() => Some(rvalue),
        _ => None,
    }
}
