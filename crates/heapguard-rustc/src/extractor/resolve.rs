//! The resolution of the callee of a call terminator: direct calls, function pointers with a
//! known provenance, `dyn Trait` calls that devirtualize or that class hierarchy analysis
//! closes, and the calls that stay unresolved.

use super::MirExtractor;
use super::callee::{Bodyless, Callee, Summaries};
use super::chain::CallChain;
use super::facts::{CompanionCall, modeled_companion_callees};
use crate::cha::{VisibleChaTargets, resolve_local_cha_targets, resolve_visible_cha_targets};
use crate::identity::NameSource;
use crate::identity::ids::{self, item_id};
use crate::indirect::{
    LocalIndirectFacts, MAX_SPEC_DEPTH, ParamSpec, SpecCall, SpecContext, SymbolicValue,
    build_call_spec_context, extract_const_provenance_facts, filter_compatible_fn_targets,
    has_symbolic_values, is_type_parameter_method, lazy_static_init_fns, symbolic_value,
};
use crate::rustc_util::{
    apply_cached_summary, fold_cached_conditions, identity_instance_env, instantiate_ty,
    instantiated_fn_sig, is_intrinsic, operand_plain_local, resolve_env,
};
use heapguard_analysis::{CallTarget, ConditionId, InstanceId, NameId, NodeId};
use heapguard_models::{
    AbstractSize, CollectionOp, CompanionKind, CompanionTiming, ExtendedEffects, Model,
    UnresolvedReason,
};
use rustc_attr_ir::LangItem;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::{Body, Operand};
use rustc_middle::ty::{
    self, GenericArgs, Instance, InstanceKind, Ty, TyCtxt, TyKind, TypeVisitableExt, TypingEnv,
};
use rustc_span::{Span, Spanned, sym};
use std::rc::Rc;

/// One call terminator of a body that the walk resolves.
pub(super) struct CallSite<'a, 'tcx> {
    /// The instance that makes the call.
    pub(super) caller: Instance<'tcx>,
    /// The typing environment of the caller.
    pub(super) typing_env: TypingEnv<'tcx>,
    /// The arguments of the call.
    pub(super) args: &'a [Spanned<Operand<'tcx>>],
    /// The indirect-call facts of the caller's body.
    pub(super) facts: &'a LocalIndirectFacts<'tcx>,
    /// The span of the call.
    pub(super) span: Span,
    /// The call chain on which the walk first reached the caller.
    pub(super) chain: &'a Rc<CallChain<'tcx>>,
    /// The specialization depth of the caller.
    pub(super) spec_depth: usize,
    /// The function pointers of the arguments of a call that has no MIR operands: the values that
    /// the settlement of a condition passes ([`ConditionExpr::values`]), by the index of the MIR
    /// local of each in the callee.
    ///
    /// [`ConditionExpr::values`]: heapguard_analysis::ConditionExpr::values
    pub(super) arg_values: Option<&'a SpecContext<'tcx>>,
}

/// How a companion call of a modeled call joins the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CompanionJoin {
    /// All its effects, ahead of the call: the model does not allocate, or its allocation cannot
    /// stand for the companion's (`Arc::make_mut` clones the payload into the block that it
    /// allocates; `Vec::resize` drops the elements that it removes where it does not allocate).
    Full,
    /// All its effects when abstract interpretation proves the call allocation-free (the clones
    /// of `Vec::resize`, the closure of `Vec::resize_with`, the clones of
    /// `Vec::extend_from_slice`), otherwise only its unknowns.
    FullIfProvenFree,
    /// Only its unknowns, after the call: the allocation of the model stands for its allocations
    /// (the element clones of `Vec::clone`, the steps of the iterator of `collect`).
    UnknownsOnly,
}

/// The callee of a call.
pub(super) struct Resolved<'tcx> {
    /// The function or functions that the call reaches.
    pub(super) target: CallTarget,
    /// The name of the callee in witnesses; none for a call that the graph leaves out.
    pub(super) name: Option<NameId>,
    /// The modeled collection operation of the callee.
    pub(super) op: Option<CollectionOp>,
    /// The size of one element of the collection of `op`.
    pub(super) elem_size: AbstractSize,
    /// The auxiliary effects of the call itself.
    pub(super) extended: ExtendedEffects,
    /// The callbacks, iterator steps, element clones or element drops that a modeled call
    /// invokes, each with how it joins the call.
    pub(super) companions: Vec<CompanionCall<'tcx>>,
    /// A target is a generic function under its own declaration, which the call reaches
    /// without its type arguments (a function pointer, class hierarchy analysis): its conditions
    /// are unknowns of the call ([`heapguard_analysis::CallEdge::generic_target`]).
    pub(super) generic_target: bool,
    /// The call is a `drop_in_place::<T>` of a type of the type parameters
    /// ([`heapguard_analysis::CallEdge::drop_glue`]).
    pub(super) drop_glue: bool,
}

impl Resolved<'_> {
    /// A call of `target`, named `name`, without a modeled collection operation or companion
    /// calls.
    pub(super) fn new(target: CallTarget, name: Option<NameId>, extended: ExtendedEffects) -> Self {
        Self {
            target,
            name,
            op: None,
            elem_size: AbstractSize::Unknown,
            extended,
            companions: Vec::new(),
            generic_target: false,
            drop_glue: false,
        }
    }

    /// A call without a known callee, named `name`.
    pub(super) fn unresolved(
        reason: UnresolvedReason,
        name: NameId,
        extended: ExtendedEffects,
    ) -> Self {
        Self::new(CallTarget::Unresolved(reason), Some(name), extended)
    }

    /// A call through the type parameters of the caller, its condition `condition`, named `name`.
    pub(super) fn condition(
        condition: ConditionId,
        name: NameId,
        extended: ExtendedEffects,
    ) -> Self {
        Self::new(CallTarget::Condition(condition), Some(name), extended)
    }

    /// A call that cannot allocate and that the graph leaves out.
    fn omitted(extended: ExtendedEffects) -> Self {
        Self::new(
            CallTarget::Unresolved(UnresolvedReason::OpaqueExternal),
            None,
            extended,
        )
    }

    /// A call of the nodes `each`, named `name`: one is a direct call, more are an indirect one.
    fn of_targets(each: EachTarget, name: NameId) -> Option<Self> {
        let target = match each.targets.as_slice() {
            [] => return None,
            [one] => CallTarget::Direct(*one),
            _ => CallTarget::Indirect(each.targets),
        };
        let mut resolved = Self::new(target, Some(name), each.extended);
        resolved.generic_target = each.generic_target;
        Some(resolved)
    }
}

/// The nodes that a call of several instances reaches ([`MirExtractor::resolve_each`]).
struct EachTarget {
    /// The distinct nodes.
    targets: Vec<NodeId>,
    /// The joined auxiliary effects of the calls.
    extended: ExtendedEffects,
    /// Some instance is a generic function under its own declaration.
    generic_target: bool,
}

/// The typing environment of an instance that a function pointer reaches: that of its declaration
/// for a polymorphic instance (the indirect index normalizes the polymorphic functions of its
/// tables to them), otherwise monomorphized when its arguments are concrete.
fn instance_env<'tcx>(
    tcx: TyCtxt<'tcx>,
    inst: Instance<'tcx>,
    caller_env: TypingEnv<'tcx>,
) -> TypingEnv<'tcx> {
    identity_instance_env(tcx, inst).unwrap_or_else(|| resolve_env(inst.args, caller_env).0)
}

impl<'tcx> MirExtractor<'_, 'tcx> {
    /// The callee of the call of `func` at `site` in `body`.
    pub(super) fn resolve_call_target(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        body: &Body<'tcx>,
        func: &Operand<'tcx>,
    ) -> Resolved<'tcx> {
        let raw_ty = match func {
            Operand::Constant(c) => c.const_.ty(),
            _ => func.ty(body, self.tcx),
        };
        let func_ty =
            instantiate_ty(self.tcx, site.caller, site.typing_env, raw_ty).unwrap_or(raw_ty);

        match func_ty.kind() {
            TyKind::FnPtr(..) => self.resolve_fn_pointer(site, func, func_ty),
            TyKind::FnDef(callee_def_id, callee_args) => {
                self.resolve_fn_def(site, *callee_def_id, callee_args.skip_binder())
            }
            _ => Resolved::unresolved(
                UnresolvedReason::FunctionPointer,
                self.graph.names.intern_owned(&func_ty.to_string()),
                ExtendedEffects::empty(),
            ),
        }
    }

    /// A call through a function pointer: its targets from `ReifyFnPointer`, `const` or
    /// `static` provenance (`LocalKey`, dispatch tables), or a 1-CFA parameter specialization.
    pub(super) fn resolve_fn_pointer(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        func: &Operand<'tcx>,
        func_ty: Ty<'tcx>,
    ) -> Resolved<'tcx> {
        let call_sig = func_ty.fn_sig(self.tcx);
        let const_facts;
        let known = match func {
            Operand::Copy(p) | Operand::Move(p) => site.facts.get_fn_targets(p),
            Operand::Constant(c) => {
                const_facts = extract_const_provenance_facts(
                    self.tcx,
                    site.caller,
                    site.typing_env,
                    c.const_,
                    site.span,
                    site.facts.max_fn_targets,
                );
                const_facts.known_fns()
            }
            Operand::RuntimeChecks(_) => None,
        };
        self.resolve_fn_candidates(site, known, Some(call_sig))
    }

    /// The call of the `fn() -> T` initializer of the `LazyLock<T, fn() -> T>` that the first
    /// argument of `site` points to: the functions of the initializer of that `static`.
    pub(super) fn resolve_lazy_static_init(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        init_ty: Ty<'tcx>,
    ) -> Resolved<'tcx> {
        let known = site.args.first().and_then(|lazy| {
            lazy_static_init_fns(
                self.tcx,
                site.caller,
                site.typing_env,
                &lazy.node,
                site.facts,
                site.span,
            )
        });
        let init_site = CallSite {
            args: &[],
            arg_values: None,
            ..*site
        };
        self.resolve_fn_candidates(&init_site, known.as_deref(), Some(init_ty.fn_sig(self.tcx)))
    }

    /// A call through a function pointer of the signature `call_sig`, when it is known, that may
    /// reach `known`.
    pub(super) fn resolve_fn_candidates(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        known: Option<&[Instance<'tcx>]>,
        call_sig: Option<ty::PolyFnSig<'tcx>>,
    ) -> Resolved<'tcx> {
        // The function pointers of an argument of a function whose callers settle them: a
        // condition of the function, which a value that may also be another function leaves
        // unknown, as the value that a condition returns.
        if let Some(fns) = known
            && let Some(value) = fns.iter().find_map(|&inst| symbolic_value(inst))
        {
            return match (fns, value) {
                ([placeholder], SymbolicValue::Argument(param)) => {
                    self.condition_of_argument(*placeholder, param)
                }
                _ => Resolved::unresolved(
                    UnresolvedReason::FunctionPointer,
                    self.graph.names.intern_static("fn_ptr"),
                    ExtendedEffects::empty(),
                ),
            };
        }
        // The functions of the signature of the call; all of them when none has it, as a call
        // through an ABI-compatible signature may reach any.
        let candidates = known.map(|fns| {
            let matched = call_sig.map_or_else(Vec::new, |call_sig| {
                filter_compatible_fn_targets(self.tcx, fns, call_sig)
            });
            if matched.is_empty() {
                fns.to_vec()
            } else {
                matched
            }
        });

        match candidates.as_deref() {
            // The method of a type parameter that the caller reified: the call resolves as a
            // call of the method in the caller, a condition unless class hierarchy analysis
            // closes its trait.
            Some(&[inst]) if is_type_parameter_method(self.tcx, inst) => {
                return self.resolve_fn_def(site, inst.def_id(), inst.args);
            }
            Some(matched)
                if matched
                    .iter()
                    .any(|&inst| is_type_parameter_method(self.tcx, inst)) => {}
            Some([inst]) => {
                let env = instance_env(self.tcx, *inst, site.typing_env);
                let mut resolved = self.finalize_resolved_instance(site, *inst, env);
                resolved.generic_target = identity_instance_env(self.tcx, *inst).is_some();
                return resolved;
            }
            Some(matched @ [_, _, ..]) => {
                let tcx = self.tcx;
                let name = self.graph.names.intern_static("fn_ptr_table");
                let each = match self.resolve_each(
                    site,
                    matched
                        .iter()
                        .map(|&inst| (inst, instance_env(tcx, inst, site.typing_env))),
                    name,
                ) {
                    Ok(each) => each,
                    Err(unknown) => return unknown,
                };
                // A table of more than one entry stays indirect even when they share a node.
                if !each.targets.is_empty() {
                    let mut resolved = Resolved::new(
                        CallTarget::Indirect(each.targets),
                        Some(name),
                        each.extended,
                    );
                    resolved.generic_target = each.generic_target;
                    return resolved;
                }
            }
            _ => {}
        }

        Resolved::unresolved(
            UnresolvedReason::FunctionPointer,
            self.graph.names.intern_static("fn_ptr"),
            ExtendedEffects::empty(),
        )
    }

    /// A call of a function item.
    pub(super) fn resolve_fn_def(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        callee_def_id: DefId,
        callee_args: GenericArgs<'tcx>,
    ) -> Resolved<'tcx> {
        let (callee_env, _) = resolve_env(callee_args, site.typing_env);

        match Instance::try_resolve(self.tcx, callee_env, callee_def_id, callee_args) {
            Ok(Some(callee_inst)) if matches!(callee_inst.def, InstanceKind::Virtual(..)) => {
                self.resolve_virtual(site, callee_def_id, callee_args)
            }
            // The drop glue of a type that needs no drop under the typing environment of the
            // caller (`u8`, or `[T]` with `T: Copy`): the drop does nothing.
            Ok(Some(Instance {
                def: InstanceKind::Shim(ty::ShimKind::DropGlue(_, None)),
                ..
            })) => Resolved::omitted(ExtendedEffects::empty()),
            // The drop glue of a type of the type parameters that may need a drop (`T`, `[T]`,
            // `[T; N]`, `Vec<T>`): the compiler builds it only for an instance, which drops its
            // own type, so it is a condition of the caller.
            Ok(resolved)
                if callee_args.has_param()
                    && matches!(
                        resolved,
                        None | Some(Instance {
                            def: InstanceKind::Shim(ty::ShimKind::DropGlue(..)),
                            ..
                        })
                    )
                    && self.tcx.is_lang_item(callee_def_id, LangItem::DropGlue)
                    && let Some(dropped) = callee_args.types().next() =>
            {
                Resolved {
                    drop_glue: true,
                    ..self.condition_of_drop(dropped)
                }
            }
            // `<fn(..) as FnOnce>::call_once(f, args)`: a call through the pointer `f`.
            // Clear `args` and `op` because `site.args` holds `[f, args_tuple]`, not the
            // unwrapped callee's positional parameters.
            // The same call that a condition settles: the functions of the pointer are the value
            // of its receiver.
            Ok(Some(callee_inst))
                if let InstanceKind::Shim(ty::ShimKind::FnPtr(_, self_ty)) = callee_inst.def
                    && self_ty.is_fn_ptr()
                    && site.args.is_empty()
                    && let Some(values) = site.arg_values =>
            {
                let known = values.iter().find_map(|(param, value)| match value {
                    ParamSpec::ConstFns(fns) if *param == 1 => Some(fns.as_slice()),
                    _ => None,
                });
                let unwrapped_site = CallSite {
                    args: &[],
                    arg_values: None,
                    ..*site
                };
                let mut resolved = self.resolve_fn_candidates(
                    &unwrapped_site,
                    known,
                    Some(self_ty.fn_sig(self.tcx)),
                );
                resolved.op = None;
                resolved
            }
            Ok(Some(callee_inst))
                if let InstanceKind::Shim(ty::ShimKind::FnPtr(_, self_ty)) = callee_inst.def
                    && self_ty.is_fn_ptr()
                    && let Some(receiver) = site.args.first() =>
            {
                let unwrapped_site = CallSite {
                    args: &[],
                    arg_values: None,
                    ..*site
                };
                let mut resolved =
                    self.resolve_fn_pointer(&unwrapped_site, &receiver.node, self_ty);
                resolved.op = None;
                resolved
            }
            // `<FnDef as FnOnce>::call_once`: unwrap concrete/polymorphic fn items (e.g.
            // `Option::Some`, `Result::Ok`, `ManuallyDrop::new`) directly without synthesizing
            // a `FnPtr` shim MIR.
            Ok(Some(callee_inst))
                if let InstanceKind::Shim(ty::ShimKind::FnPtr(_, self_ty)) = callee_inst.def
                    && let TyKind::FnDef(inner_did, inner_args) = *self_ty.kind() =>
            {
                let unwrapped_site = CallSite {
                    args: &[],
                    arg_values: None,
                    ..*site
                };
                let mut resolved =
                    self.resolve_fn_def(&unwrapped_site, inner_did, inner_args.skip_binder());
                resolved.op = None;
                resolved
            }
            Ok(Some(callee_inst)) => self.finalize_resolved_instance(site, callee_inst, callee_env),
            Ok(None) => self.resolve_without_instance(site, callee_def_id, callee_args, callee_env),
            Err(_) => Resolved::unresolved(
                UnresolvedReason::MissingMir,
                self.intern(NameSource::Item(callee_def_id)),
                ExtendedEffects::empty(),
            ),
        }
    }

    /// A `dyn Trait` call: devirtualized when the receiver came from one or more known types
    /// (`&Concrete as &dyn Trait`, `Box<Concrete>`, a closed private field), else closed by class
    /// hierarchy analysis, else of the effect of the contract of its trait method, else
    /// unresolved.
    fn resolve_virtual(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        callee_def_id: DefId,
        callee_args: GenericArgs<'tcx>,
    ) -> Resolved<'tcx> {
        // `Any::type_id` and `Error::type_id` return a compile-time `TypeId`.
        if self
            .models
            .model(Instance::new_raw(callee_def_id, callee_args))
            == Some(Model::Omitted)
        {
            return Resolved::omitted(ExtendedEffects::empty());
        }
        let name = self.intern(NameSource::Item(callee_def_id));
        let receiver_types = site
            .args
            .first()
            .and_then(|a| operand_plain_local(&a.node))
            .and_then(|local| site.facts.get_unsize_set(local));
        if let Some(concrete_tys) = receiver_types
            && let Some(resolved) =
                self.devirtualize(site, callee_def_id, callee_args, concrete_tys, name)
        {
            return resolved;
        }

        if let Some(resolved_cha) =
            self.try_resolve_virtual_cha(site, callee_def_id, callee_args, name)
        {
            return resolved_cha;
        }

        // Unresolved for `--closed-world`, whose index may close it in a later round.
        self.unresolved_virtual_methods.insert(callee_def_id);
        if let Some(resolved) = self.contract_call(callee_def_id, name, ExtendedEffects::empty()) {
            return resolved;
        }
        Resolved::unresolved(
            UnresolvedReason::DynamicDispatch,
            name,
            ExtendedEffects::empty(),
        )
    }

    /// The call of the trait method `callee_def_id`, named `name`, on each of `concrete_tys`,
    /// when every one resolves to an implementation.
    fn devirtualize(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        callee_def_id: DefId,
        callee_args: GenericArgs<'tcx>,
        concrete_tys: &[Ty<'tcx>],
        name: NameId,
    ) -> Option<Resolved<'tcx>> {
        let mut resolved_insts = Vec::with_capacity(concrete_tys.len());
        for &self_ty in concrete_tys {
            // A type of the type parameters of the caller (the closure that a generic body passes
            // as `&mut dyn FnMut`) resolves under the caller's typing environment, as the calls of
            // the body do: its calls through the parameters become conditions.
            if self_ty.has_infer()
                || self_ty.has_placeholders()
                || self_ty.has_escaping_bound_vars()
                || self_ty.references_error()
            {
                return None;
            }
            let new_args = self.tcx.mk_args_from_iter(
                std::iter::once(ty::GenericArg::from(self_ty)).chain(callee_args.iter().skip(1)),
            );
            let (devirt_env, _) = resolve_env(new_args, site.typing_env);
            match Instance::try_resolve(self.tcx, devirt_env, callee_def_id, new_args) {
                Ok(Some(devirt_inst)) if !matches!(devirt_inst.def, InstanceKind::Virtual(..)) => {
                    if !resolved_insts.iter().any(|(prev, _)| *prev == devirt_inst) {
                        resolved_insts.push((devirt_inst, devirt_env));
                    }
                }
                _ => return None,
            }
        }
        if let [(devirt_inst, devirt_env)] = resolved_insts.as_slice()
            && concrete_tys.len() == 1
        {
            return Some(self.finalize_resolved_instance(site, *devirt_inst, *devirt_env));
        }
        match self.resolve_each(site, resolved_insts, name) {
            Ok(each) => Resolved::of_targets(each, name),
            Err(unknown) => Some(unknown),
        }
    }

    /// A call of a trait method that no instance resolves, with the arguments `callee_args` under
    /// `callee_env`: a rule that needs no body ([`MirExtractor::bodyless`]), a `dyn Trait` or
    /// type-parameter call that class hierarchy analysis may close, or a function without MIR.
    fn resolve_without_instance(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        callee_def_id: DefId,
        callee_args: GenericArgs<'tcx>,
        callee_env: TypingEnv<'tcx>,
    ) -> Resolved<'tcx> {
        // The rules read the trait method with the arguments of the call, as they read a provided
        // method that an instance resolves to.
        let item = Instance::new_raw(callee_def_id, callee_args);
        let id = ids::instance_id(self.tcx, item);
        let callee = self.callee(item, callee_env, id);
        let ext = callee.extended;
        match self.bodyless(&callee, Summaries::None) {
            Some(Bodyless::Free) => return Resolved::omitted(ext),
            Some(rule) => {
                let node_id = self.insert_callee_node(&callee, false);
                self.apply_bodyless(node_id, rule);
                return self.described_call(node_id, item, callee_env);
            }
            None => {}
        }
        let Callee {
            name: name_with_args,
            ..
        } = callee;

        let is_dyn = callee_args
            .types()
            .any(|t| matches!(t.peel_refs().kind(), TyKind::Dynamic(..)));
        // A trait method of a type parameter in a polymorphic body (`source.size()` with
        // `S: Source`): any implementation may run, so it is a condition of the caller unless CHA
        // closes the trait. Monomorphized instances resolve it to the impl.
        let item_name = self.intern(NameSource::Item(callee_def_id));
        if !is_dyn && !callee_args.has_param() {
            return Resolved::unresolved(UnresolvedReason::MissingMir, item_name, ext);
        }
        // A borrow that keeps a value of placeholders for the call leaves it a condition, whose
        // settlement checks that the instance writes no function behind the borrow.
        let kept = site.args.iter().any(|arg| {
            operand_plain_local(&arg.node)
                .is_some_and(|local| site.facts.condition_kept.contains(&local))
        });
        if !kept
            && let Some(resolved_cha) =
                self.try_resolve_virtual_cha(site, callee_def_id, callee_args, item_name)
        {
            return resolved_cha;
        }
        self.unresolved_virtual_methods.insert(callee_def_id);
        if is_dyn {
            self.contract_call(callee_def_id, item_name, ext)
                .unwrap_or_else(|| {
                    Resolved::unresolved(UnresolvedReason::DynamicDispatch, item_name, ext)
                })
        } else {
            let values = self.call_values(site);
            self.condition_of_trait_method(callee_def_id, callee_args, values, name_with_args, ext)
        }
    }

    /// Resolves each instance at `site`: the distinct nodes, the joined auxiliary effects, and
    /// whether an instance is a generic function under its own declaration. An instance that
    /// stays unresolved (one past the recursion limit, which the walk does not enter) leaves the
    /// whole call, named `name`, unknown: `Err` holds that call. An instance that the graph leaves
    /// out cannot allocate and gives no node.
    fn resolve_each(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        instances: impl IntoIterator<Item = (Instance<'tcx>, TypingEnv<'tcx>)>,
        name: NameId,
    ) -> Result<EachTarget, Resolved<'tcx>> {
        let mut each = EachTarget {
            targets: Vec::new(),
            extended: ExtendedEffects::empty(),
            generic_target: false,
        };
        for (inst, env) in instances {
            each.generic_target |= identity_instance_env(self.tcx, inst).is_some();
            let resolved = self.finalize_resolved_instance(site, inst, env);
            each.extended |= resolved.extended;
            let nodes = resolved.target.targets();
            if nodes.is_empty() && resolved.name.is_some() {
                return Err(Resolved::new(resolved.target, Some(name), each.extended));
            }
            for node in nodes {
                if !each.targets.contains(node) {
                    each.targets.push(*node);
                }
            }
        }
        Ok(each)
    }

    /// A `dyn Trait` or type-parameter call that class hierarchy analysis closes: automatically
    /// for local traits closed by privacy (private, `pub(crate)`, sealed, or of a binary crate),
    /// and through the workspace index of `--closed-world`. Under the index, the impls that this
    /// crate sees join the call graph, so the solve closes a cycle through the trait; the cached
    /// summaries of the index stand for the impls of the other workspace crates.
    fn try_resolve_virtual_cha(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        callee_def_id: DefId,
        callee_args: GenericArgs<'tcx>,
        name: NameId,
    ) -> Option<Resolved<'tcx>> {
        if let Some(cha_targets) =
            resolve_local_cha_targets(self.tcx, callee_def_id, callee_args, site.typing_env)
        {
            match self.resolve_each(site, cha_targets, name) {
                Ok(each) => {
                    if let Some(resolved) = Resolved::of_targets(each, name) {
                        return Some(resolved);
                    }
                }
                Err(unknown) => return Some(unknown),
            }
        }

        let index = self.cha_index?;
        let cha_entries = index.closes(
            item_id(self.tcx, callee_def_id),
            &self.trait_method_path(callee_def_id),
        )?;

        let (live, visible_crates) = match resolve_visible_cha_targets(
            self.tcx,
            callee_def_id,
            callee_args,
            site.typing_env,
            &index.workspace_crates,
        ) {
            VisibleChaTargets::Resolved { targets, crates } => (targets, crates),
            VisibleChaTargets::Open => return None,
            // The cached summaries of all impls.
            VisibleChaTargets::Unresolved => (Vec::new(), Vec::new()),
        };
        let mut each = match self.resolve_each(site, live, name) {
            Ok(each) => each,
            Err(unknown) => return Some(unknown),
        };
        for entry in
            cha_entries.filter(|entry| !visible_crates.contains(&entry.impl_block.crate_id()))
        {
            each.extended |= entry.summary.extended_effects;
            let id = ids::cha(entry.method);
            let nid = if let Some(existing) = self.graph.node_of(id) {
                existing
            } else {
                let impl_name = self.graph.names.intern_owned(&entry.name);
                let nid = self.graph.get_or_insert_node(id, impl_name, None, false);
                // The impl has no instance arguments here: its conditions are unknowns.
                apply_cached_summary(&mut self.graph, nid, &entry.summary);
                fold_cached_conditions(
                    &mut self.graph,
                    nid,
                    &entry.summary,
                    &[],
                    UnresolvedReason::GenericIndirectTarget,
                );
                nid
            };
            if !each.targets.contains(&nid) {
                each.targets.push(nid);
            }
        }
        Resolved::of_targets(each, name)
    }

    /// The node of `callee_inst`, with a bounded 1-CFA specialization for `&dyn Trait`,
    /// `&mut dyn FnMut`, `fn(..)` and `&'static LocalKey<T>` arguments when the callee has MIR;
    /// the walk enters it unless a rule gives its effects without its body. A node that the walk
    /// has yet to enter past the recursion limit leaves the call unresolved.
    pub(super) fn finalize_resolved_instance(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        callee_inst: Instance<'tcx>,
        callee_env: TypingEnv<'tcx>,
    ) -> Resolved<'tcx> {
        if is_intrinsic(callee_inst) {
            // `catch_unwind(try_fn, data, catch_fn)` calls `try_fn(data)`, the function that
            // calls the closure of `std::panic::catch_unwind`. `catch_fn` only takes the payload
            // of a panic, like the rest of the unwind machinery of `std::panicking`.
            if self
                .tcx
                .intrinsic(callee_inst.def_id())
                .is_some_and(|intrinsic| intrinsic.name == ty::Intrinsic::Rustc(sym::catch_unwind))
                && let Some(try_fn) = site.args.first()
                && let Some(&try_fn_ty) =
                    instantiated_fn_sig(self.tcx, callee_inst).inputs().first()
            {
                let try_site = CallSite {
                    args: &[],
                    arg_values: None,
                    ..*site
                };
                return self.resolve_fn_pointer(&try_site, &try_fn.node, try_fn_ty);
            }
            let mut ext = self.models.extended(callee_inst.def_id());
            if self.tcx.is_foreign_item(callee_inst.def_id()) {
                ext |= ExtendedEffects::FFI;
            }
            return Resolved::omitted(ext);
        }

        let (spec, next_spec_depth) = self.specialize(site, callee_inst, callee_env);
        let is_local = callee_inst.def_id().is_local();
        let callee_env = spec.as_ref().map_or(callee_env, |spec| spec.env);
        let callee_node = self.register_instance(
            callee_inst,
            callee_env,
            is_local,
            spec.as_ref().map(|spec| (spec.id, &spec.ctx)),
        );
        let spec_ctx = match spec {
            Some(spec) => {
                // Its calls through the values of the caller's type parameters are the caller's
                // conditions.
                if spec.polymorphic {
                    self.graph.node_mut(callee_node).is_polymorphic = true;
                }
                spec.ctx
            }
            None => SpecContext::new(),
        };
        let node = self.graph.node(callee_node);
        // The summary of another crate with conditions waits, like a body, for the walk to
        // settle them with the arguments of the instance.
        if node.is_model_derived && !self.pending_settles.contains_key(&callee_node) {
            return self.described_call(callee_node, callee_inst, callee_env);
        }
        let name = node.name;
        let ext = node.local_extended;
        if self.visited.contains(&callee_node) {
            return Resolved::new(CallTarget::Direct(callee_node), Some(name), ext);
        }
        let chain = CallChain::call(site.chain, callee_inst);
        if chain.recursion() > self.max_recursion {
            return Resolved::new(
                CallTarget::Unresolved(UnresolvedReason::RecursionLimit),
                Some(name),
                ext,
            );
        }
        self.enqueue(
            callee_node,
            callee_inst,
            callee_env,
            Rc::clone(&chain),
            spec_ctx,
            next_spec_depth,
        );
        self.link_fn_body(
            callee_node,
            callee_inst,
            callee_env,
            &chain,
            next_spec_depth,
        );
        Resolved::new(CallTarget::Direct(callee_node), Some(name), ext)
    }

    /// The call of the node `callee_node`, whose effects a rule gives without its body, as
    /// `instance` under `typing_env`: the modeled collection operation and the companion calls of
    /// its model.
    fn described_call(
        &self,
        callee_node: NodeId,
        instance: Instance<'tcx>,
        typing_env: TypingEnv<'tcx>,
    ) -> Resolved<'tcx> {
        let node = self.graph.node(callee_node);
        let mut resolved = Resolved::new(
            CallTarget::Direct(callee_node),
            Some(node.name),
            node.local_extended,
        );
        let Some(meta) = self.modeled_meta.get(&callee_node) else {
            return resolved;
        };
        resolved.op = Some(meta.op);
        resolved.elem_size = meta.elem_size.clone();
        // Only a model that may allocate a block can stand for the allocations of its
        // companions: one that at most reallocates or frees, or an unknown one, counts as free
        // here, so its companions join in full.
        let model_free = !node.local_effects.may_allocate();
        for companion in meta.companions {
            if companion == CompanionKind::None {
                continue;
            }
            let join = match companion.timing() {
                CompanionTiming::IfProvenFree if !model_free => CompanionJoin::FullIfProvenFree,
                CompanionTiming::IfModelFree if !model_free => CompanionJoin::UnknownsOnly,
                CompanionTiming::IfModelFree
                | CompanionTiming::IfProvenFree
                | CompanionTiming::Always => CompanionJoin::Full,
            };
            let first = resolved.companions.len();
            modeled_companion_callees(
                self.tcx,
                typing_env,
                instance,
                companion,
                &mut resolved.companions,
            );
            for call in &mut resolved.companions[first..] {
                call.join = join;
            }
        }
        resolved
    }

    /// The 1-CFA specialization of the call of `callee_inst` at `site`, and the specialization
    /// depth of the callee; none past the specialization depth or the specializations of one
    /// node.
    fn specialize(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        callee_inst: Instance<'tcx>,
        callee_env: TypingEnv<'tcx>,
    ) -> (Option<Specialization<'tcx>>, usize) {
        let none = (None, site.spec_depth);
        if site.spec_depth >= MAX_SPEC_DEPTH {
            return none;
        }
        let InstanceKind::Item(did) = callee_inst.def else {
            return none;
        };
        if self.tcx.is_foreign_item(did) {
            return none;
        }
        let candidate_spec = if let Some(values) = site.arg_values {
            values.clone()
        } else if self.tcx.is_mir_available(did) {
            build_call_spec_context(
                self.tcx,
                &SpecCall {
                    caller_instance: site.caller,
                    caller_env: site.typing_env,
                    callee_inst,
                    callee_env,
                    callee_body: self.tcx.optimized_mir(did),
                    args: site.args,
                    facts: site.facts,
                    index: &self.indirect_index,
                    call_span: site.span,
                },
            )
        } else {
            self.summary_argument_spec(site, callee_inst)
        };
        // Values that hold the caller's type parameters (the method of a type parameter that it
        // reified) mean what the caller's environment tells about them: the callee is a
        // polymorphic body under that environment. A callee under its own declaration in another
        // generic context (the impl that CHA closes a trait with) has parameters of its own,
        // which that environment does not tell: such values do not specialize it.
        let holds_params = |value: &ParamSpec<'tcx>| match value {
            ParamSpec::ConstFns(fns) => fns
                .iter()
                .any(|&inst| inst.args.has_param() && symbolic_value(inst).is_none()),
            ParamSpec::UnsizeConcrete(ty) => ty.has_param(),
        };
        let mut candidate_spec = candidate_spec;
        if callee_inst.args.has_param() && callee_env != site.typing_env {
            candidate_spec.retain(|(_, value)| !holds_params(value));
        }
        if candidate_spec.is_empty() {
            return none;
        }
        let caller_params = candidate_spec.iter().any(|(_, value)| holds_params(value));
        let env = if caller_params {
            site.typing_env
        } else {
            callee_env
        };
        // The calls of the callee through those values, or through the argument placeholders of
        // the caller, are the caller's conditions.
        let polymorphic = caller_params || has_symbolic_values(&candidate_spec);
        let base = ids::with_env(self.tcx, callee_inst, env.param_env);
        let id = ids::specialized(self.tcx, base, &candidate_spec);
        if self.graph.node_of(id).is_none() {
            let count = self.spec_counts.entry((base, polymorphic)).or_default();
            if *count >= self.max_specializations {
                return none;
            }
            *count += 1;
        }
        let spec = Specialization {
            ctx: candidate_spec,
            id,
            env,
            polymorphic,
        };
        (Some(spec), site.spec_depth + 1)
    }
}

/// A 1-CFA specialization of a callee ([`MirExtractor::specialize`]).
struct Specialization<'tcx> {
    /// The values of the parameters.
    ctx: SpecContext<'tcx>,
    /// The id of the node.
    id: InstanceId,
    /// The typing environment of the node.
    env: TypingEnv<'tcx>,
    /// Some value holds the caller's type parameters or argument placeholders.
    polymorphic: bool,
}
