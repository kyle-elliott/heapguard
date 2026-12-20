//! The 1-CFA specializations of a callee for the known function pointers and `dyn` types of
//! its arguments, and their keys.

use super::{
    CrateIndirectIndex, LocalIndirectFacts, ParamSpec, SpecContext, is_dyn_value_ty,
    operand_const_fns, operand_unsize_ty,
};
use crate::identity::CanonicalPrinter;
use crate::rustc_util::{
    instantiate_ty, instantiated_fn_sig, is_formatter_adt, operand_plain_local,
};
use rustc_attr_ir::LangItem;
use rustc_hash::FxHashSet;
use rustc_hir::def::DefKind;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::{self, Body, Operand};
use rustc_middle::ty::{
    self, Instance, InstanceKind, Ty, TyCtxt, TyKind, TypeSuperVisitable, TypeVisitable,
    TypeVisitableExt, TypeVisitor, TypingEnv, Unnormalized,
};
use rustc_span::{Span, Spanned};
use std::borrow::Cow;
use std::ops::ControlFlow;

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

/// The suffix of the report key of a node that a 1-CFA specialization `spec_ctx` tells apart from
/// the instance of its name: ` [spec:p0=dyn:Ty;p1=fn:[f,g]]`, by the canonical paths of
/// `printer`.
pub(crate) fn format_spec_suffix<'tcx>(
    printer: &CanonicalPrinter<'tcx>,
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
                printer.write_ty(*ty, &mut out);
            }
            ParamSpec::ConstFns(fns) => {
                // Every function, in one order, so the suffix does not depend on the order in
                // which the caller passes them.
                let mut fn_names: Vec<String> = fns
                    .iter()
                    .map(|inst| {
                        let mut name = String::new();
                        if let InstanceKind::Virtual(_, index) = inst.def {
                            // A placeholder ([`super::symbolic`]).
                            let _ = write!(name, "sym:{index}");
                        } else {
                            printer.write_instance(inst.def_id(), inst.args, &mut name);
                        }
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

/// Whether the safe generic function `callee` writes into the memory behind its argument `arg`
/// only function pointers that the memory already holds, by parametricity: the function pointers
/// of the argument are values of type parameters of its declared type, and the function receives
/// no other value of those parameters, returns none, and has no bound on them that makes one.
///
/// A function generic in a parameter `P` can write a value of `P` only when it has one: a bound
/// that makes one (`P: Default`, `I: Iterator<Item = P>`), another argument or a `'static` bound
/// (`dyn Any` downcasts to a type that it names) would give it one, and a returned value that may
/// hold a function pointer (`Wrapper<'_, P>`, `&mut P`) would let a later call write through it.
/// The bounds of the `Fn*` traits, auto traits, `Sized`, `Copy` and `Clone` make no value that
/// the memory does not hold. A parameter whose argument holds no function pointer (the `I` of
/// `Filter<I, P>` for a slice iterator) puts none there, whatever its bounds. This trusts that the
/// function casts no pointer to the memory to another type in `unsafe` code and that no
/// specialization of a trait singles out a function pointer type, as a generic function cannot
/// name one otherwise.
pub(super) fn keeps_parametric_argument<'tcx>(
    tcx: TyCtxt<'tcx>,
    index: &CrateIndirectIndex<'tcx>,
    typing_env: TypingEnv<'tcx>,
    callee: Instance<'tcx>,
    arg: usize,
) -> bool {
    let InstanceKind::Item(def_id) = callee.def else {
        return false;
    };
    if !matches!(tcx.def_kind(def_id), DefKind::Fn | DefKind::AssocFn) {
        return false;
    }
    let sig = tcx.fn_sig(def_id).instantiate_identity().skip_binder();
    let Some(&declared) = sig.inputs().get(arg) else {
        return false;
    };
    if !sig.safety().is_safe() {
        return false;
    }
    let Some(params) = fn_ptr_params(tcx, index, typing_env, callee, declared) else {
        return false;
    };
    if params.is_empty() {
        return true;
    }
    let params = params.as_slice();
    let is_param =
        |ty: Ty<'tcx>| matches!(ty.kind(), TyKind::Param(p) if params.contains(&p.index));
    let other_inputs = sig
        .inputs()
        .iter()
        .enumerate()
        .any(|(other, &input)| other != arg && mentions(input, params));
    if other_inputs
        || index.may_hold_fn_ptr(tcx, typing_env, instantiated_fn_sig(tcx, callee).output())
    {
        return false;
    }
    let clauses = tcx.clauses_of(def_id).instantiate_identity(tcx).clauses;
    clauses.into_iter().all(|clause| {
        let clause = clause.skip_normalization();
        if !mentions(clause, params) {
            return true;
        }
        match clause.kind().skip_binder() {
            ty::ClauseKind::Trait(pred) => {
                is_param(pred.self_ty())
                    && is_inert_trait(tcx, pred.def_id())
                    && !pred
                        .trait_ref
                        .args
                        .iter()
                        .skip(1)
                        .any(|a| mentions(a, params))
            }
            // `<P as FnOnce<A>>::Output == R`: what a call of `P` returns.
            ty::ClauseKind::Projection(pred) => {
                let term = pred.projection_term;
                is_param(term.self_ty())
                    && tcx
                        .fn_trait_kind_from_def_id(term.trait_def_id(tcx))
                        .is_some()
                    && !term.args.iter().skip(1).any(|a| mentions(a, params))
                    && !mentions(pred.term, params)
            }
            ty::ClauseKind::TypeOutlives(ty::OutlivesClause(_, region)) => !region.is_static(),
            ty::ClauseKind::WellFormed(_) => true,
            _ => false,
        }
    })
}

/// The type parameters of `declared`, a declared argument type of `callee`, whose arguments may
/// hold a function pointer, when the rest of `declared` holds none; none when a part of
/// `declared` may hold one (a function pointer type, a projection).
fn fn_ptr_params<'tcx>(
    tcx: TyCtxt<'tcx>,
    index: &CrateIndirectIndex<'tcx>,
    typing_env: TypingEnv<'tcx>,
    callee: Instance<'tcx>,
    declared: Ty<'tcx>,
) -> Option<Vec<u32>> {
    let declared_env = TypingEnv::non_body_analysis(tcx, callee.def_id());
    let mut params = Vec::new();
    let mut seen = FxHashSet::default();
    let mut pending = vec![declared];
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
            | TyKind::FnDef(..) => {}
            // A trait object of a trait of the parameters (`dyn Make<P>`) may make a value of one;
            // another one reaches its functions through its vtable (`UnsizeLattice`).
            TyKind::Dynamic(..) if !ty.has_type_flags(ty::TypeFlags::HAS_TY_PARAM) => {}
            TyKind::Param(param) => {
                let actual = callee.args.type_at(param.index as usize);
                if !params.contains(&param.index) && index.may_hold_fn_ptr(tcx, typing_env, actual)
                {
                    params.push(param.index);
                }
            }
            TyKind::Ref(_, inner, _)
            | TyKind::RawPtr(inner, _)
            | TyKind::Slice(inner)
            | TyKind::Array(inner, _)
            | TyKind::Pat(inner, _) => pending.push(*inner),
            TyKind::Tuple(tys) => pending.extend(tys.iter()),
            TyKind::Adt(adt, args) => {
                pending.extend(args.types());
                for field in adt.all_fields() {
                    let field_ty = field.ty(tcx, *args);
                    pending.push(
                        tcx.try_normalize_erasing_regions(declared_env, field_ty)
                            .ok()?,
                    );
                }
            }
            TyKind::Alias(..) => {
                match tcx.try_normalize_erasing_regions(declared_env, Unnormalized::new(ty)) {
                    Ok(normalized) if normalized != ty => pending.push(normalized),
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    Some(params)
}

/// Whether a bound of a type parameter by the trait `trait_def_id` makes no value of it: the
/// `Fn*` traits call it, auto traits and `Sized` have no method, `Copy` and `Clone` copy a value.
fn is_inert_trait(tcx: TyCtxt<'_>, trait_def_id: DefId) -> bool {
    tcx.trait_is_auto(trait_def_id)
        || tcx.fn_trait_kind_from_def_id(trait_def_id).is_some()
        || matches!(
            tcx.as_lang_item(trait_def_id),
            Some(
                LangItem::Sized
                    | LangItem::MetaSized
                    | LangItem::PointeeSized
                    | LangItem::Copy
                    | LangItem::Clone
                    | LangItem::Tuple
            )
        )
}

/// Whether `value` mentions one of the type parameters of the indices `params`.
fn mentions<'tcx>(value: impl TypeVisitable<TyCtxt<'tcx>>, params: &[u32]) -> bool {
    value.visit_with(&mut MentionsParams(params)).is_break()
}

/// Breaks at a mention of one of the type parameters of its indices.
struct MentionsParams<'a>(&'a [u32]);

impl<'tcx> TypeVisitor<TyCtxt<'tcx>> for MentionsParams<'_> {
    type Result = ControlFlow<()>;

    fn visit_ty(&mut self, ty: Ty<'tcx>) -> Self::Result {
        if let TyKind::Param(param) = ty.kind()
            && self.0.contains(&param.index)
        {
            return ControlFlow::Break(());
        }
        ty.super_visit_with(self)
    }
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

/// Whether a constant of `ty`, or any memory reachable from it, may carry function-pointer or
/// vtable provenance. Plain scalar, slice, array and `Freeze`-like data constants (such as large
/// lookup tables of integers or enums) hold neither and need not be evaluated by CTFE.
pub(super) fn may_hold_const_provenance<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> bool {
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
            | TyKind::FnDef(..) => return false,
            TyKind::FnPtr(..) | TyKind::Dynamic(..) | TyKind::RawPtr(..) => return true,
            TyKind::Ref(_, inner, _)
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
            | TyKind::FnDef(..) => {}
            TyKind::Ref(_, inner, _)
            | TyKind::Slice(inner)
            | TyKind::Array(inner, _)
            | TyKind::Pat(inner, _) => pending.push(*inner),
            TyKind::Tuple(tys) => pending.extend(tys.iter()),
            TyKind::Closure(_, args) => pending.push(args.as_closure().tupled_upvars_ty()),
            TyKind::Adt(adt, args) => {
                if adt.is_union() {
                    return true;
                }
                for field in adt.all_fields() {
                    let field_ty = field.ty(tcx, *args);
                    match tcx.try_normalize_erasing_regions(typing_env, field_ty) {
                        Ok(normalized) => pending.push(normalized),
                        Err(_) => return true,
                    }
                }
            }
            TyKind::Alias(..) => {
                match tcx.try_normalize_erasing_regions(typing_env, Unnormalized::new(ty)) {
                    Ok(normalized) if normalized != ty => pending.push(normalized),
                    _ => return true,
                }
            }
            _ => return true,
        }
    }
    false
}

/// Whether an unevaluated constant of `ty` (other than a direct `static` item) could evaluate to
/// a thin pointer (`ConstValue::Scalar(Scalar::Ptr(..))`) referencing a static that the indirect
/// analysis tracks (interior-mutable statics such as `LazyLock`/`OnceLock`/`AtomicPtr`, or
/// statics that may hold function-pointer or vtable provenance).
pub(super) fn may_refer_tracked_static<'tcx>(
    tcx: TyCtxt<'tcx>,
    index: &CrateIndirectIndex<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> bool {
    match ty.kind() {
        TyKind::Bool
        | TyKind::Char
        | TyKind::Int(_)
        | TyKind::Uint(_)
        | TyKind::Float(_)
        | TyKind::Str
        | TyKind::Never
        | TyKind::FnDef(..)
        | TyKind::FnPtr(..)
        | TyKind::Array(..)
        | TyKind::Slice(..) => false,
        TyKind::Tuple(tys) if tys.is_empty() => false,
        TyKind::Ref(_, pointee, mir::Mutability::Not) => {
            if matches!(
                pointee.kind(),
                TyKind::Slice(_) | TyKind::Str | TyKind::Dynamic(..)
            ) {
                return false;
            }
            !pointee.is_freeze(tcx, typing_env)
                || index.may_hold_const_provenance(tcx, typing_env, *pointee)
        }
        _ => true,
    }
}

/// The function pointers of the argument `arg` of a call with the facts `facts` of the caller,
/// when they are known: the values of the [`ConditionKind::Argument`] conditions of the summary
/// of the callee.
///
/// [`ConditionKind::Argument`]: heapguard_analysis::ConditionKind::Argument
pub(crate) fn argument_fns<'tcx>(
    tcx: TyCtxt<'tcx>,
    (caller_instance, caller_env): (Instance<'tcx>, TypingEnv<'tcx>),
    arg: &Operand<'tcx>,
    facts: &LocalIndirectFacts<'tcx>,
    span: Span,
) -> Option<Vec<Instance<'tcx>>> {
    operand_const_fns(tcx, caller_instance, caller_env, arg, facts, span).map(Cow::into_owned)
}
