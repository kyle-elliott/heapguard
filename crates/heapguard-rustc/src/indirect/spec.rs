//! The 1-CFA specializations of a callee for the known function pointers and `dyn` types of
//! its arguments, and their keys.

use super::{
    LocalIndirectFacts, ParamSpec, SpecContext, instantiate_ty_local, operand_const_fns,
    operand_unsize_ty,
};
use rustc_middle::mir::{self, Body, Operand};
use rustc_middle::ty::{Instance, Ty, TyCtxt, TyKind, TypingEnv};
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
        // Closure invocation via `Fn::call(&c, (a, b, ...))`: unpack tuple elements onto params 2..=N.
        if let Operand::Copy(p) | Operand::Move(p) = &args[1].node
            && p.projection.is_empty()
            && let Some(tuple_elems) = facts.tuple_args.get(&p.local)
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
    let param_ty = instantiate_ty_local(tcx, callee_inst, callee_typing_env, raw_param_ty)
        .unwrap_or(raw_param_ty);

    // 1. Check for `&dyn Trait` / `&mut dyn FnMut` / `Box<dyn Trait>` argument devirtualization
    if is_dyn_param(tcx, param_ty)
        && let Some(concrete_ty) =
            operand_unsize_ty(tcx, caller_instance, caller_env, arg_op, facts, call_span)
    {
        specs.push((param_idx, ParamSpec::UnsizeConcrete(concrete_ty)));
        return;
    }

    // 2. Check for `fn(...)` pointer or `&'static LocalKey<T>` / const-table argument specialization
    if ty_may_hold_fn_ptr(tcx, param_ty)
        && let Some(fns) = operand_const_fns(
            tcx,
            caller_instance,
            caller_env,
            arg_op,
            &facts.fn_targets,
            call_span,
        )
        && !fns.is_empty()
    {
        specs.push((param_idx, ParamSpec::ConstFns(fns)));
    }
}

/// Format a deterministic suffix for a `SpecContext` so specialized graph nodes have unique keys.
pub(crate) fn format_spec_suffix<'tcx>(
    tcx: TyCtxt<'tcx>,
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
                let _ = write!(out, "p{idx}=dyn:{ty}");
            }
            ParamSpec::ConstFns(fns) => {
                let _ = write!(out, "p{idx}=fn:[");
                for (fn_idx, inst) in fns.iter().take(4).enumerate() {
                    if fn_idx > 0 {
                        out.push(',');
                    }
                    let _ = write!(
                        out,
                        "{}",
                        tcx.def_path_str_with_args(inst.def_id(), inst.args)
                    );
                }
                let _ = write!(out, ";{}]", fns.len());
            }
        }
    }
    out.push(']');
    out
}

fn is_dyn_param<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    let inner = ty.peel_refs();
    if matches!(inner.kind(), TyKind::Dynamic(..)) {
        return true;
    }
    if let TyKind::Adt(adt, args) = inner.kind() {
        if adt.is_box()
            && let Some(t) = args.types().next()
        {
            return matches!(t.kind(), TyKind::Dynamic(..));
        }
        let path = tcx.def_path_str(adt.did());
        if path.ends_with("::Formatter") {
            return true;
        }
        if path.ends_with("::Option")
            && let Some(t) = args.types().next()
        {
            return is_dyn_param(tcx, t);
        }
    }
    false
}

fn ty_may_hold_fn_ptr<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    ty_may_hold_fn_ptr_depth(tcx, ty, 0)
}

fn ty_may_hold_fn_ptr_depth<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>, depth: usize) -> bool {
    if depth > 2 {
        return false;
    }
    let inner = ty.peel_refs();
    match inner.kind() {
        TyKind::FnPtr(..) | TyKind::Slice(_) | TyKind::Array(..) => true,
        TyKind::Adt(adt, args) => {
            let path = tcx.def_path_str(adt.did());
            if path.ends_with("::LocalKey") {
                return true;
            }
            if path.ends_with("::Option")
                && let Some(t) = args.types().next()
            {
                return ty_may_hold_fn_ptr_depth(tcx, t, depth + 1);
            }
            if adt.is_struct() {
                for field in adt.all_fields() {
                    let fty = tcx.type_of(field.did).skip_binder();
                    if ty_may_hold_fn_ptr_depth(tcx, fty, depth + 1) {
                        return true;
                    }
                }
            }
            false
        }
        _ => false,
    }
}
