//! The resolution of the callee of a call terminator: direct calls, function pointers with a
//! known provenance, `dyn Trait` calls that devirtualize or that class hierarchy analysis
//! closes, and the calls that stay unresolved.

use super::MirExtractor;
use super::callee::{Bodyless, Callee, Summaries};
use super::drops::caller_drop_free_params;
use super::facts::{CompanionCall, modeled_companion_callees};
use super::names::{InstanceKey, strip_global_alloc_suffix};
use crate::cha::{VisibleChaTargets, resolve_local_cha_targets, resolve_visible_cha_targets};
use crate::indirect::{
    LocalIndirectFacts, MAX_SPEC_DEPTH, MAX_SPECS_PER_NODE, SpecCall, SpecContext,
    build_call_spec_context, extract_const_provenance_facts, filter_compatible_fn_targets,
    format_spec_suffix, lazy_static_init_fns,
};
use crate::rustc_util::{
    apply_cached_summary, canonical_def_key, identity_instance_env, instantiate_ty,
    instantiated_fn_sig, is_concrete_monomorphic, is_intrinsic, operand_plain_local, resolve_env,
};
use heapguard_analysis::{CallTarget, NodeId};
use heapguard_models::{
    AbstractSize, CollectionOp, CompanionKind, CompanionTiming, ExtendedEffects, UnresolvedReason,
    classify_extended_effects,
};
use rustc_attr_ir::LangItem;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::{Body, Operand};
use rustc_middle::ty::{
    self, GenericArgs, Instance, InstanceKind, Ty, TyCtxt, TyKind, TypeVisitableExt, TypingEnv,
};
use rustc_span::{Span, Spanned, sym};
use std::fmt::Write;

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
    /// The call depth of the caller.
    pub(super) depth: usize,
    /// The specialization depth of the caller.
    pub(super) spec_depth: usize,
}

/// How the companion calls of a modeled call join the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CompanionJoin {
    /// All their effects, ahead of the call: the model does not allocate, or the companion runs
    /// where the model allocates (`Arc::make_mut`).
    Full,
    /// All their effects when abstract interpretation proves the call allocation-free
    /// (`Vec::resize`, `Vec::resize_with`, `Vec::extend_from_slice`), otherwise only their
    /// unknowns.
    FullIfProvenFree,
    /// Only their unknowns, after the call: the allocation of the model stands for their
    /// allocations (the element clones of `Vec::clone`, the steps of the iterator of `collect`).
    UnknownsOnly,
}

/// The callee of a call.
pub(super) struct Resolved<'tcx> {
    /// The function or functions that the call reaches.
    pub(super) target: CallTarget,
    /// The name of the callee in witnesses; empty for a call that the graph leaves out.
    pub(super) display: String,
    /// The modeled collection operation of the callee.
    pub(super) op: Option<CollectionOp>,
    /// The size of one element of the collection of `op`.
    pub(super) elem_size: AbstractSize,
    /// The auxiliary effects of the call itself.
    pub(super) extended: ExtendedEffects,
    /// The callbacks, iterator steps, or element clones that a modeled call invokes.
    pub(super) companions: Vec<CompanionCall<'tcx>>,
    /// How `companions` join the call.
    pub(super) companion_join: CompanionJoin,
}

impl Resolved<'_> {
    /// A call of `target` without a modeled collection operation or companion calls.
    fn new(target: CallTarget, display: String, extended: ExtendedEffects) -> Self {
        Self {
            target,
            display,
            op: None,
            elem_size: AbstractSize::Unknown,
            extended,
            companions: Vec::new(),
            companion_join: CompanionJoin::Full,
        }
    }

    /// A call without a known callee.
    pub(super) fn unresolved(
        reason: UnresolvedReason,
        display: String,
        extended: ExtendedEffects,
    ) -> Self {
        Self::new(CallTarget::Unresolved(reason), display, extended)
    }

    /// A call that cannot allocate and that the graph leaves out.
    fn omitted(extended: ExtendedEffects) -> Self {
        Self::unresolved(UnresolvedReason::OpaqueExternal, String::new(), extended)
    }

    /// A call of the nodes `targets`: one is a direct call, more are an indirect one.
    fn of_targets(targets: Vec<NodeId>, display: &str, extended: ExtendedEffects) -> Option<Self> {
        let target = match targets.as_slice() {
            [] => return None,
            [one] => CallTarget::Direct(*one),
            _ => CallTarget::Indirect(targets),
        };
        Some(Self::new(target, display.to_owned(), extended))
    }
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
                func_ty.to_string(),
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
        self.resolve_fn_candidates(site, known, call_sig)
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
        let init_site = CallSite { args: &[], ..*site };
        self.resolve_fn_candidates(&init_site, known.as_deref(), init_ty.fn_sig(self.tcx))
    }

    /// A call through a function pointer of the signature `call_sig` that may reach `known`.
    fn resolve_fn_candidates(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        known: Option<&[Instance<'tcx>]>,
        call_sig: ty::PolyFnSig<'tcx>,
    ) -> Resolved<'tcx> {
        // The functions of the signature of the call; all of them when none has it, as a call
        // through an ABI-compatible signature may reach any.
        let candidates = known.map(|fns| {
            let matched = filter_compatible_fn_targets(self.tcx, fns, call_sig);
            if matched.is_empty() {
                fns.to_vec()
            } else {
                matched
            }
        });

        match candidates.as_deref() {
            Some([inst]) => {
                let env = instance_env(self.tcx, *inst, site.typing_env);
                return self.finalize_resolved_instance(site, *inst, env);
            }
            Some(matched @ [_, _, ..]) => {
                let tcx = self.tcx;
                let display = "fn_ptr_table";
                let (targets, extended) = match self.resolve_each(
                    site,
                    matched
                        .iter()
                        .map(|&inst| (inst, instance_env(tcx, inst, site.typing_env))),
                    display,
                ) {
                    Ok(resolved) => resolved,
                    Err(unknown) => return unknown,
                };
                // A table of more than one entry stays indirect even when they share a node.
                if !targets.is_empty() {
                    return Resolved::new(
                        CallTarget::Indirect(targets),
                        display.to_owned(),
                        extended,
                    );
                }
            }
            _ => {}
        }

        Resolved::unresolved(
            UnresolvedReason::FunctionPointer,
            "fn_ptr".to_owned(),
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
            // own type, so it is a drop of a type parameter.
            Ok(resolved)
                if callee_args.has_param()
                    && matches!(
                        resolved,
                        None | Some(Instance {
                            def: InstanceKind::Shim(ty::ShimKind::DropGlue(..)),
                            ..
                        })
                    )
                    && self.tcx.is_lang_item(callee_def_id, LangItem::DropGlue) =>
            {
                Resolved::unresolved(
                    UnresolvedReason::TypeParameterDrop,
                    strip_global_alloc_suffix(self.names.with_args(callee_def_id, callee_args)),
                    ExtendedEffects::empty(),
                )
            }
            // `<fn(..) as FnOnce>::call_once(f, args)`: a call through the pointer `f`.
            // Clear `args` and `op` because `site.args` holds `[f, args_tuple]`, not the
            // unwrapped callee's positional parameters.
            Ok(Some(callee_inst))
                if let InstanceKind::Shim(ty::ShimKind::FnPtr(_, self_ty)) = callee_inst.def
                    && self_ty.is_fn_ptr()
                    && let Some(receiver) = site.args.first() =>
            {
                let unwrapped_site = CallSite { args: &[], ..*site };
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
                let unwrapped_site = CallSite { args: &[], ..*site };
                let mut resolved =
                    self.resolve_fn_def(&unwrapped_site, inner_did, inner_args.skip_binder());
                resolved.op = None;
                resolved
            }
            Ok(Some(callee_inst)) => self.finalize_resolved_instance(site, callee_inst, callee_env),
            Ok(None) => self.resolve_without_instance(site, callee_def_id, callee_args, callee_env),
            Err(_) => Resolved::unresolved(
                UnresolvedReason::MissingMir,
                self.names.def_path(callee_def_id),
                ExtendedEffects::empty(),
            ),
        }
    }

    /// A `dyn Trait` call: devirtualized when the receiver came from one or more known types
    /// (`&Concrete as &dyn Trait`, `Box<Concrete>`, a closed private field), else closed by class
    /// hierarchy analysis, else unresolved.
    fn resolve_virtual(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        callee_def_id: DefId,
        callee_args: GenericArgs<'tcx>,
    ) -> Resolved<'tcx> {
        // `Any::type_id` and `Error::type_id` return a compile-time `TypeId`.
        let virt_path = self.names.def_path(callee_def_id);
        if matches!(
            virt_path.as_str(),
            "core::any::Any::type_id"
                | "std::any::Any::type_id"
                | "core::error::Error::type_id"
                | "std::error::Error::type_id"
        ) {
            return Resolved::omitted(ExtendedEffects::empty());
        }

        let receiver_types = site
            .args
            .first()
            .and_then(|a| operand_plain_local(&a.node))
            .and_then(|local| site.facts.get_unsize_set(local));
        if let Some(concrete_tys) = receiver_types
            && let Some(resolved) =
                self.devirtualize(site, callee_def_id, callee_args, concrete_tys, &virt_path)
        {
            return resolved;
        }

        if let Some(resolved_cha) =
            self.try_resolve_virtual_cha(site, callee_def_id, callee_args, &virt_path)
        {
            return resolved_cha;
        }

        self.unresolved_virtual_methods.insert(callee_def_id);
        Resolved::unresolved(
            UnresolvedReason::DynamicDispatch,
            virt_path,
            ExtendedEffects::empty(),
        )
    }

    /// The call of the trait method `callee_def_id` on each of `concrete_tys`, when every one
    /// resolves to an implementation.
    fn devirtualize(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        callee_def_id: DefId,
        callee_args: GenericArgs<'tcx>,
        concrete_tys: &[Ty<'tcx>],
        virt_path: &str,
    ) -> Option<Resolved<'tcx>> {
        let mut resolved_insts = Vec::with_capacity(concrete_tys.len());
        for &self_ty in concrete_tys {
            if !is_concrete_monomorphic(self_ty) {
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
        match self.resolve_each(site, resolved_insts, virt_path) {
            Ok((targets, extended)) => Resolved::of_targets(targets, virt_path, extended),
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
        let key = self.names.instance_key(item);
        let callee = self.callee(item, callee_env, key);
        let ext = callee.extended;
        match self.bodyless(&callee, Summaries::None) {
            Some(Bodyless::Free) => return Resolved::omitted(ext),
            Some(rule) => {
                let node_id = self.insert_callee_node(callee, false);
                self.apply_bodyless(node_id, rule);
                return self.described_call(node_id, item, callee_env);
            }
            None => {}
        }
        let Callee {
            def_path,
            display: display_with_args,
            ..
        } = callee;

        let is_dyn = callee_args
            .types()
            .any(|t| matches!(t.peel_refs().kind(), TyKind::Dynamic(..)));
        // A trait method of a type parameter in a polymorphic body (`source.size()` with
        // `S: Source`): any implementation may run, so it is unknown unless CHA closes the
        // trait. Monomorphized instances resolve it to the impl.
        let reason = if is_dyn {
            UnresolvedReason::DynamicDispatch
        } else if callee_args.has_param() {
            UnresolvedReason::TypeParameter
        } else {
            return Resolved::unresolved(UnresolvedReason::MissingMir, def_path, ext);
        };
        if let Some(resolved_cha) =
            self.try_resolve_virtual_cha(site, callee_def_id, callee_args, &def_path)
        {
            return resolved_cha;
        }
        self.unresolved_virtual_methods.insert(callee_def_id);
        let display = if is_dyn { def_path } else { display_with_args };
        Resolved::unresolved(reason, display, ext)
    }

    /// Resolves each instance at `site`: the distinct nodes and the joined auxiliary effects. An
    /// instance that stays unresolved (one past the call depth limit, which the walk does not
    /// enter) leaves the whole call, named `display`, unknown: `Err` holds that call. An instance
    /// that the graph leaves out cannot allocate and gives no node.
    fn resolve_each(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        instances: impl IntoIterator<Item = (Instance<'tcx>, TypingEnv<'tcx>)>,
        display: &str,
    ) -> Result<(Vec<NodeId>, ExtendedEffects), Resolved<'tcx>> {
        let mut targets = Vec::new();
        let mut extended = ExtendedEffects::empty();
        for (inst, env) in instances {
            let resolved = self.finalize_resolved_instance(site, inst, env);
            extended |= resolved.extended;
            let nodes = resolved.target.targets();
            if nodes.is_empty() && !resolved.display.is_empty() {
                return Err(Resolved::new(resolved.target, display.to_owned(), extended));
            }
            for node in nodes {
                if !targets.contains(node) {
                    targets.push(*node);
                }
            }
        }
        Ok((targets, extended))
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
        virt_path: &str,
    ) -> Option<Resolved<'tcx>> {
        if let Some(cha_targets) =
            resolve_local_cha_targets(self.tcx, callee_def_id, callee_args, site.typing_env)
        {
            match self.resolve_each(site, cha_targets, virt_path) {
                Ok((targets, extended)) => {
                    if let Some(resolved) = Resolved::of_targets(targets, virt_path, extended) {
                        return Some(resolved);
                    }
                }
                Err(unknown) => return Some(unknown),
            }
        }

        let index = self.cha_index?;
        let trait_method_key = canonical_def_key(self.tcx, callee_def_id);
        let trait_crate = self.tcx.stable_crate_id(callee_def_id.krate).as_u64();
        let cha_entries = index.closes(trait_crate, &trait_method_key, virt_path)?;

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
        let (mut targets, mut extended) = match self.resolve_each(site, live, virt_path) {
            Ok(resolved) => resolved,
            Err(unknown) => return Some(unknown),
        };
        // The node of an impl names its crate: two crates of one name (two workspace members with
        // one `[lib] name`) give their impls the same cache key.
        let mut cha_key = String::new();
        for entry in cha_entries.filter(|entry| !visible_crates.contains(&entry.impl_crate)) {
            cha_key.clear();
            let _ = write!(
                cha_key,
                "cha::{:x}::{}",
                entry.impl_crate, entry.impl_cache_key
            );
            extended |= entry.summary.extended_effects;
            let nid = if let Some(existing) = self.graph.get_node_by_key(&cha_key) {
                existing
            } else {
                let nid = self.graph.get_or_insert_node(
                    cha_key.as_str(),
                    entry.impl_display_name.as_str(),
                    entry.summary.def_path.as_str(),
                    false,
                );
                apply_cached_summary(self.graph.node_mut(nid), &entry.summary);
                nid
            };
            if !targets.contains(&nid) {
                targets.push(nid);
            }
        }
        Resolved::of_targets(targets, virt_path, extended)
    }

    /// The node of `callee_inst`, with a bounded 1-CFA specialization for `&dyn Trait`,
    /// `&mut dyn FnMut`, `fn(..)` and `&'static LocalKey<T>` arguments when the callee has MIR;
    /// the walk enters it unless a rule gives its effects without its body.
    fn finalize_resolved_instance(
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
                let try_site = CallSite { args: &[], ..*site };
                return self.resolve_fn_pointer(&try_site, &try_fn.node, try_fn_ty);
            }
            let def_path = self.names.def_path(callee_inst.def_id());
            let ext = classify_extended_effects(
                &def_path,
                self.tcx.is_foreign_item(callee_inst.def_id()),
            );
            return Resolved::omitted(ext);
        }

        let (spec, next_spec_depth) = self.specialize(site, callee_inst, callee_env);
        let (spec_ctx, spec_key) =
            spec.map_or((SpecContext::new(), None), |(ctx, key)| (ctx, Some(key)));
        let is_local = callee_inst.def_id().is_local();
        let callee_node = self.register_instance(callee_inst, callee_env, is_local, spec_key);
        let node = self.graph.node(callee_node);
        if node.is_model_derived {
            return self.described_call(callee_node, callee_inst, callee_env);
        }
        let display = node.display_name.clone();
        let ext = node.local_extended;
        let target = if site.depth < self.max_call_depth {
            self.enqueue(
                callee_node,
                callee_inst,
                callee_env,
                site.depth + 1,
                spec_ctx,
                next_spec_depth,
            );
            self.link_fn_body(
                callee_node,
                callee_inst,
                callee_env,
                site.depth + 1,
                next_spec_depth,
            );
            CallTarget::Direct(callee_node)
        } else {
            CallTarget::Unresolved(UnresolvedReason::RecursionDepthLimit)
        };
        Resolved::new(target, display, ext)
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
            node.display_name.clone(),
            node.local_extended,
        );
        let Some(meta) = self.modeled_meta.get(&callee_node) else {
            return resolved;
        };
        resolved.op = Some(meta.op);
        resolved.elem_size = meta.elem_size.clone();
        if meta.companion != CompanionKind::None {
            // Only a model that may allocate a block can stand for the allocations of its
            // companions: one that at most reallocates or frees, or an unknown one, counts as
            // free here, so its companions join in full.
            let model_free = !node.local_effects.may_allocate();
            resolved.companion_join = match meta.companion.timing() {
                CompanionTiming::IfProvenFree if !model_free => CompanionJoin::FullIfProvenFree,
                CompanionTiming::IfModelFree if !model_free => CompanionJoin::UnknownsOnly,
                CompanionTiming::IfModelFree
                | CompanionTiming::IfProvenFree
                | CompanionTiming::Always => CompanionJoin::Full,
            };
            resolved.companions =
                modeled_companion_callees(self.tcx, typing_env, instance, meta.companion);
        }
        resolved
    }

    /// The 1-CFA specialization of the call of `callee_inst` at `site` with the key of its node,
    /// and the specialization depth of the callee; none past the depth limits or the
    /// specializations of one node.
    fn specialize(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        callee_inst: Instance<'tcx>,
        callee_env: TypingEnv<'tcx>,
    ) -> (Option<(SpecContext<'tcx>, InstanceKey)>, usize) {
        let none = (None, site.spec_depth);
        if site.spec_depth >= MAX_SPEC_DEPTH || site.depth >= self.max_call_depth {
            return none;
        }
        let InstanceKind::Item(did) = callee_inst.def else {
            return none;
        };
        if !self.tcx.is_mir_available(did) || self.tcx.is_foreign_item(did) {
            return none;
        }
        let candidate_spec = build_call_spec_context(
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
        );
        if candidate_spec.is_empty() {
            return none;
        }
        let mut key = self.names.instance_key(callee_inst);
        key.push_drop_free(caller_drop_free_params(self.tcx, callee_inst, callee_env));
        let base_len = key.key.len();
        key.key
            .push_str(&format_spec_suffix(self.tcx, &self.names, &candidate_spec));
        if self.graph.get_node_by_key(&key.key).is_none() {
            let base_key = &key.key[..base_len];
            match self.spec_counts.get_mut(base_key) {
                Some(count) if *count >= MAX_SPECS_PER_NODE => return none,
                Some(count) => *count += 1,
                None => {
                    self.spec_counts.insert(base_key.to_owned(), 1);
                }
            }
        }
        (Some((candidate_spec, key)), site.spec_depth + 1)
    }
}
