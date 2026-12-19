//! The 1-CFA specializations of a callee for the known function pointers and `dyn` types of
//! its arguments, and their keys.

use super::{
    CrateIndirectIndex, LocalIndirectFacts, ParamSpec, SpecContext, is_dyn_value_ty,
    operand_const_fns, operand_unsize_ty,
};
use crate::extractor::Names;
use crate::rustc_util::{instantiate_ty, is_formatter_adt, operand_plain_local};
use rustc_hash::FxHashSet;
use rustc_middle::mir::{self, Body, Operand};
use rustc_middle::ty::{Instance, Ty, TyCtxt, TyKind, TypingEnv, Unnormalized};
use rustc_span::{Span, Spanned};

/// One call whose callee the walk may specialize.
#[derive(Clone, Copy)]
pub(crate) struct SpecCall<'a, 'tcx> {
    /// The instance that makes the call.
    pub(crate) caller_instance: Instance<'tcx>,
    /// The typing environment of the caller.
    pub(crate) caller_env: TypingEnv<'tcx>,
    /// The callee.
    pub(crate) callee_inst: Instance<'tcx>,
    /// The typing environment of the callee's arguments.
    pub(crate) callee_env: TypingEnv<'tcx>,
    /// The MIR of the callee.
    pub(crate) callee_body: &'a Body<'tcx>,
    /// The arguments of the call.
    pub(crate) args: &'a [Spanned<Operand<'tcx>>],
    /// The indirect-call facts of the caller's body.
    pub(crate) facts: &'a LocalIndirectFacts<'tcx>,
    /// The crate-wide index of the walk.
    pub(crate) index: &'a CrateIndirectIndex<'tcx>,
    /// The span of the call.
    pub(crate) call_span: Span,
}

/// Build a 1-CFA `SpecContext` for a callee invocation when any call-site argument carries
/// a concrete unsized type (`&dyn Trait` / `&mut dyn FnMut`) or a known closed set of `fn_ptr`s
/// (including `&'static LocalKey<T>` or `ReifyFnPointer`) matching a callee formal parameter
/// that can benefit from specialization.
pub(crate) fn build_call_spec_context<'tcx>(
    tcx: TyCtxt<'tcx>,
    call: &SpecCall<'_, 'tcx>,
) -> SpecContext<'tcx> {
    let SpecCall {
        callee_inst,
        callee_body,
        args,
        facts,
        ..
    } = *call;
    let mut specs = SpecContext::new();
    let is_closure_call = matches!(
        tcx.def_kind(callee_inst.def_id()),
        rustc_hir::def::DefKind::Closure
    );

    if is_closure_call && args.len() == 2 {
        // Closure invocation via `Fn::call(&c, (a, b, ...))`: the closure's captures on param 1,
        // the tuple elements unpacked onto params 2..=N.
        maybe_push_param_spec(tcx, call, 1, &args[0].node, &mut specs);
        if let Some(tuple_local) = operand_plain_local(&args[1].node)
            && let Some(tuple_elems) = facts.tuple_args.get(&tuple_local)
        {
            for (idx, elem_op) in tuple_elems.iter().enumerate() {
                let param_idx = idx + 2;
                if param_idx <= callee_body.arg_count {
                    maybe_push_param_spec(tcx, call, param_idx, elem_op, &mut specs);
                }
            }
        }
        return specs;
    }

    for (idx, arg) in args.iter().enumerate() {
        let param_idx = idx + 1;
        if param_idx > callee_body.arg_count {
            break;
        }
        maybe_push_param_spec(tcx, call, param_idx, &arg.node, &mut specs);
    }

    specs
}

/// The specialization of parameter `param_idx` for the argument `arg_op`, when it has one.
fn maybe_push_param_spec<'tcx>(
    tcx: TyCtxt<'tcx>,
    call: &SpecCall<'_, 'tcx>,
    param_idx: usize,
    arg_op: &Operand<'tcx>,
    specs: &mut SpecContext<'tcx>,
) {
    let SpecCall {
        caller_instance,
        caller_env,
        callee_inst,
        callee_env: callee_typing_env,
        callee_body,
        facts,
        call_span,
        ..
    } = *call;
    let raw_param_ty = callee_body.local_decls[mir::Local::from_usize(param_idx)].ty;
    let param_ty =
        instantiate_ty(tcx, callee_inst, callee_typing_env, raw_param_ty).unwrap_or(raw_param_ty);

    // 1. Check for `&dyn Trait` / `&mut dyn FnMut` / `Box<dyn Trait>` argument devirtualization
    if is_dyn_param(tcx, param_ty)
        && let Some(concrete_ty) =
            operand_unsize_ty(tcx, caller_instance, caller_env, arg_op, facts, call_span)
    {
        specs.push((param_idx, ParamSpec::UnsizeConcrete(concrete_ty)));
        return;
    }

    // 2. Check for `fn(...)` pointer or `&'static LocalKey<T>` / const-table argument specialization
    if call.index.may_hold_fn_ptr(tcx, callee_typing_env, param_ty)
        && let Some(fns) =
            operand_const_fns(tcx, caller_instance, caller_env, arg_op, facts, call_span)
    {
        specs.push((param_idx, ParamSpec::ConstFns(fns.into_owned())));
    }
}

/// Format a deterministic suffix for a `SpecContext` so specialized graph nodes have unique keys;
/// `names` names the closures and crates that a printed path does not tell apart, as in the keys
/// of instances.
pub(crate) fn format_spec_suffix<'tcx>(
    tcx: TyCtxt<'tcx>,
    names: &Names<'tcx>,
    spec_ctx: &[(usize, ParamSpec<'tcx>)],
) -> String {
    use std::fmt::Write;
    if spec_ctx.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(16 + spec_ctx.len() * 32);
    out.push_str(" [spec:");
    for (part_idx, (idx, spec)) in spec_ctx.iter().enumerate() {
        if part_idx > 0 {
            out.push(';');
        }
        match spec {
            ParamSpec::UnsizeConcrete(ty) => {
                let _ = write!(out, "p{idx}=dyn:");
                let from = out.len();
                let _ = write!(out, "{ty}");
                names.append_unprinted_ty(&mut out, from, *ty);
            }
            ParamSpec::ConstFns(fns) => {
                // Every function, in one order: two sets that print alike share one node, and
                // one set reached in two orders keeps one.
                let mut fn_names: Vec<String> = fns
                    .iter()
                    .map(|inst| {
                        let mut name = tcx.def_path_str_with_args(inst.def_id(), inst.args);
                        names.append_unprinted(&mut name, inst.def_id(), inst.args);
                        name
                    })
                    .collect();
                fn_names.sort_unstable();
                let _ = write!(out, "p{idx}=fn:[{}]", fn_names.join(","));
            }
        }
    }
    out.push(']');
    out
}

fn is_dyn_param<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    is_dyn_value_ty(tcx, ty)
        || matches!(
            ty.peel_refs().kind(),
            TyKind::Adt(adt, _) if is_formatter_adt(tcx, adt.did())
        )
}

/// Whether a value of `ty`, or the memory that it points to, may hold a function pointer: a
/// type that this cannot tell (a type parameter, an opaque type) may.
pub(super) fn may_hold_fn_ptr<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> bool {
    // Fast path for primitives and single-level wrappers (avoids allocating `Vec` + `FxHashSet`
    // for the vast majority of MIR locals).
    let mut cur = ty;
    loop {
        match cur.kind() {
            TyKind::Bool
            | TyKind::Char
            | TyKind::Int(_)
            | TyKind::Uint(_)
            | TyKind::Float(_)
            | TyKind::Str
            | TyKind::Never
            | TyKind::FnDef(..)
            | TyKind::Dynamic(..) => return false,
            TyKind::FnPtr(..) => return true,
            TyKind::Ref(_, inner, _)
            | TyKind::RawPtr(inner, _)
            | TyKind::Slice(inner)
            | TyKind::Array(inner, _)
            | TyKind::Pat(inner, _) => cur = *inner,
            TyKind::Tuple(tys) if tys.is_empty() => return false,
            _ => break,
        }
    }

    let mut seen = FxHashSet::default();
    let mut pending = vec![cur];
    while let Some(ty) = pending.pop() {
        if !seen.insert(ty) {
            continue;
        }
        match ty.kind() {
            TyKind::Bool
            | TyKind::Char
            | TyKind::Int(_)
            | TyKind::Uint(_)
            | TyKind::Float(_)
            | TyKind::Str
            | TyKind::Never
            | TyKind::FnDef(..)
            // A `dyn` value reaches its functions through its vtable (`UnsizeLattice`).
            | TyKind::Dynamic(..) => {}
            TyKind::Ref(_, inner, _)
            | TyKind::RawPtr(inner, _)
            | TyKind::Slice(inner)
            | TyKind::Array(inner, _)
            | TyKind::Pat(inner, _) => pending.push(*inner),
            TyKind::Tuple(tys) => pending.extend(tys.iter()),
            TyKind::Closure(_, args) => pending.push(args.as_closure().tupled_upvars_ty()),
            TyKind::Adt(adt, args) => {
                // `PhantomData<T>` stands for the `T`s that an untyped pointer reaches (`Vec`).
                pending.extend(args.types());
                for field in adt.all_fields() {
                    let field_ty = field.ty(tcx, *args);
                    match tcx.try_normalize_erasing_regions(typing_env, field_ty) {
                        Ok(normalized) => pending.push(normalized),
                        Err(_) => return true,
                    }
                }
            }
            TyKind::Alias(..) => match tcx.try_normalize_erasing_regions(typing_env, Unnormalized::new(ty)) {
                Ok(normalized) if normalized != ty => pending.push(normalized),
                _ => return true,
            },
            _ => return true,
        }
    }
    false
}
