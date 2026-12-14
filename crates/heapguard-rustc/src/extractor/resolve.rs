//! The resolution of the callee of a call terminator: direct calls, function pointers with a
//! known provenance, `dyn Trait` calls that devirtualize or that class hierarchy analysis
//! closes, and the calls that stay unresolved.

use super::MirExtractor;
use super::facts::{
    CompanionCall, is_known_pure_stdlib, modeled_companion_callees, peel_refs_and_box,
};
use super::names::strip_global_alloc_suffix;
use crate::assume::CalleeNames;
use crate::cha::{
    MAX_WORKSPACE_CHA_TARGETS, VisibleChaTargets, resolve_local_cha_targets,
    resolve_visible_cha_targets,
};
use crate::indirect::{
    LocalIndirectFacts, MAX_SPEC_DEPTH, MAX_SPECS_PER_NODE, SpecCall, SpecContext,
    build_call_spec_context, extract_const_provenance_facts, filter_compatible_fn_targets,
    format_spec_suffix, lazy_static_init_fns,
};
use crate::rustc_util::{
    apply_cached_summary, canonical_def_key, instantiate_ty, is_concrete_monomorphic,
    operand_plain_local, resolve_env,
};
use heapguard_analysis::{CallTarget, NodeId};
use heapguard_models::{
    AbstractSize, CallTypeContext, CollectionOp, CompanionKind, CompanionTiming, ExtendedEffects,
    UnresolvedReason, classify_extended_effects,
};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::{Body, Operand};
use rustc_middle::ty::{
    self, GenericArgs, Instance, InstanceKind, Ty, TyCtxt, TyKind, TypeVisitableExt, TypingEnv,
};
use rustc_span::{Span, Spanned};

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
    /// All their effects, ahead of the call: the model is allocation-free, or the companion runs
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
    /// A call without a known callee.
    fn unresolved(reason: UnresolvedReason, display: String, extended: ExtendedEffects) -> Self {
        Self {
            target: CallTarget::Unresolved(reason),
            display,
            op: None,
            elem_size: AbstractSize::Unknown,
            extended,
            companions: Vec::new(),
            companion_join: CompanionJoin::Full,
        }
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
        Some(Self {
            target,
            display: display.to_owned(),
            op: None,
            elem_size: AbstractSize::Unknown,
            extended,
            companions: Vec::new(),
            companion_join: CompanionJoin::Full,
        })
    }
}

/// The typing environment of an instance: monomorphized when its arguments are concrete.
fn instance_env<'tcx>(
    tcx: TyCtxt<'tcx>,
    inst: Instance<'tcx>,
    caller_env: TypingEnv<'tcx>,
) -> TypingEnv<'tcx> {
    // Whole-crate indirect-index entries normalize polymorphic fn items to their own identity
    // `GenericArgs`, whose parameters belong to `inst`'s own `ParamEnv` rather than `caller_env`.
    if inst.args.has_param() && inst.args == GenericArgs::identity_for_item(tcx, inst.def_id()) {
        return TypingEnv::non_body_analysis(tcx, inst.def_id());
    }
    resolve_env(inst.args, caller_env).0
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
                let (targets, extended) = self.resolve_each(
                    site,
                    matched
                        .iter()
                        .map(|&inst| (inst, instance_env(tcx, inst, site.typing_env))),
                );
                // A table of more than one entry stays indirect even when they share a node.
                if !targets.is_empty() {
                    return Resolved {
                        target: CallTarget::Indirect(targets),
                        display: "fn_ptr_table".to_owned(),
                        op: None,
                        elem_size: AbstractSize::Unknown,
                        extended,
                        companions: Vec::new(),
                        companion_join: CompanionJoin::Full,
                    };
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
            Ok(None) => self.resolve_without_instance(site, callee_def_id, callee_args),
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
        let virt_path = self.names.model_path(callee_def_id);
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

        self.unresolved_virtual_methods
            .insert(canonical_def_key(self.tcx, callee_def_id));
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
        for &cty in concrete_tys {
            let concrete_inner = peel_refs_and_box(self.tcx, cty);
            if !is_concrete_monomorphic(concrete_inner) {
                return None;
            }
            let new_args = self.tcx.mk_args_from_iter(
                std::iter::once(ty::GenericArg::from(concrete_inner))
                    .chain(callee_args.iter().skip(1)),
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
        let (targets, extended) = self.resolve_each(site, resolved_insts);
        Resolved::of_targets(targets, virt_path, extended)
    }

    /// A call of a function item without an instance: a model of the standard library, an
    /// allocation-free function, a `dyn Trait` or type-parameter call that class hierarchy
    /// analysis may close, or a function without MIR.
    fn resolve_without_instance(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        callee_def_id: DefId,
        callee_args: GenericArgs<'tcx>,
    ) -> Resolved<'tcx> {
        let def_path = self.names.model_path(callee_def_id);
        let ext = classify_extended_effects(&def_path, self.tcx.is_foreign_item(callee_def_id));
        let cache_key = canonical_def_key(self.tcx, callee_def_id);
        let display_with_args =
            strip_global_alloc_suffix(self.names.with_args(callee_def_id, callee_args));
        if self.assume.trusts_callee(&CalleeNames {
            def_path: &def_path,
            cache_key: &cache_key,
            display: &display_with_args,
            link_symbol: None,
        }) {
            return Resolved::omitted(ext);
        }
        let default_ctx = CallTypeContext::default();
        if let Some(lookup) = self.models.lookup(&def_path, None, &default_ctx) {
            let node_id = self.graph.get_or_insert_node(
                display_with_args,
                def_path.clone(),
                def_path.clone(),
                false,
            );
            let node = self.graph.node_mut(node_id);
            node.cache_key = cache_key;
            node.local_extended |= ext;
            let (op, elem_size) = match self.apply_model_lookup(node_id, lookup, &default_ctx) {
                Some((op, elem_size)) => (Some(op), elem_size),
                None => (None, AbstractSize::Unknown),
            };
            return Resolved {
                target: CallTarget::Direct(node_id),
                display: def_path,
                op,
                elem_size,
                extended: ext,
                companions: Vec::new(),
                companion_join: CompanionJoin::Full,
            };
        }

        if matches!(self.tcx.def_kind(callee_def_id), DefKind::Ctor(..))
            || is_known_pure_stdlib(self.tcx, callee_def_id, &def_path, Some(callee_args))
        {
            return Resolved::omitted(ext);
        }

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
        self.unresolved_virtual_methods.insert(cache_key);
        let display = if is_dyn { def_path } else { display_with_args };
        Resolved::unresolved(reason, display, ext)
    }

    /// Resolves each instance at `site`: the distinct direct targets and the joined auxiliary
    /// effects.
    fn resolve_each(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        instances: impl IntoIterator<Item = (Instance<'tcx>, TypingEnv<'tcx>)>,
    ) -> (Vec<NodeId>, ExtendedEffects) {
        let mut targets = Vec::new();
        let mut extended = ExtendedEffects::empty();
        for (inst, env) in instances {
            let resolved = self.finalize_resolved_instance(site, inst, env);
            extended |= resolved.extended;
            if let CallTarget::Direct(node) = resolved.target
                && !targets.contains(&node)
            {
                targets.push(node);
            }
        }
        (targets, extended)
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
            let (targets, extended) = self.resolve_each(
                site,
                cha_targets.into_iter().map(|(inst, env, _)| (inst, env)),
            );
            if let Some(resolved) = Resolved::of_targets(targets, virt_path, extended) {
                return Some(resolved);
            }
        }

        let index = self.cha_index?;
        let trait_method_key = canonical_def_key(self.tcx, callee_def_id);
        let cha_entries = index
            .lookup(&trait_method_key, virt_path)
            .filter(|entries| entries.len() <= MAX_WORKSPACE_CHA_TARGETS)?;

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
        let mut targets = Vec::with_capacity(cha_entries.len());
        let mut extended = ExtendedEffects::empty();
        for (inst, env) in live {
            let resolved = self.finalize_resolved_instance(site, inst, env);
            extended |= resolved.extended;
            // `finalize_resolved_instance` gives one node, or none past the call depth limit,
            // which leaves the call unknown.
            match resolved.target.targets() {
                [node] => {
                    if !targets.contains(node) {
                        targets.push(*node);
                    }
                }
                _ => {
                    return Some(Resolved::unresolved(
                        UnresolvedReason::RecursionDepthLimit,
                        virt_path.to_owned(),
                        extended,
                    ));
                }
            }
        }
        let mut cha_key = String::new();
        for entry in cha_entries
            .iter()
            .filter(|entry| !visible_crates.contains(&entry.impl_crate))
        {
            cha_key.clear();
            cha_key.push_str("cha::");
            cha_key.push_str(&entry.impl_cache_key);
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
    /// the walk enters it unless a model or a summary gives its effects.
    fn finalize_resolved_instance(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        callee_inst: Instance<'tcx>,
        callee_env: TypingEnv<'tcx>,
    ) -> Resolved<'tcx> {
        if matches!(
            callee_inst.def,
            InstanceKind::Intrinsic(_) | InstanceKind::LlvmIntrinsic(_)
        ) {
            let def_path = self.names.model_path(callee_inst.def_id());
            let ext = classify_extended_effects(
                &def_path,
                self.tcx.is_foreign_item(callee_inst.def_id()),
            );
            return Resolved::omitted(ext);
        }

        let (spec_ctx, next_spec_depth) = self.specialize(site, callee_inst, callee_env);
        let is_local = callee_inst.def_id().is_local();
        let callee_node = self.register_instance(callee_inst, callee_env, is_local, &spec_ctx);
        let node = self.graph.node(callee_node);
        let display = node.display_name.clone();
        let ext = node.local_extended;
        let is_model_derived = node.is_model_derived;
        let local_effects = node.local_effects;
        let (op, elem_size, companion) = self
            .modeled_meta
            .get(&callee_node)
            .map_or((None, AbstractSize::Unknown, CompanionKind::None), |meta| {
                (Some(meta.op), meta.elem_size.clone(), meta.companion)
            });

        let mut companions = Vec::new();
        let mut companion_join = CompanionJoin::Full;
        let mut target = CallTarget::Direct(callee_node);
        if is_model_derived {
            if companion != CompanionKind::None {
                let model_free =
                    local_effects.is_allocation_free() || !local_effects.may_allocate();
                companion_join = match companion.timing() {
                    CompanionTiming::IfProvenFree if !model_free => CompanionJoin::FullIfProvenFree,
                    CompanionTiming::IfModelFree if !model_free => CompanionJoin::UnknownsOnly,
                    CompanionTiming::IfModelFree
                    | CompanionTiming::IfProvenFree
                    | CompanionTiming::Always => CompanionJoin::Full,
                };
                companions =
                    modeled_companion_callees(self.tcx, callee_env, callee_inst, companion);
            }
        } else if site.depth < self.max_call_depth {
            self.enqueue(
                callee_node,
                callee_inst,
                callee_env,
                site.depth + 1,
                spec_ctx,
                next_spec_depth,
            );
        } else {
            target = CallTarget::Unresolved(UnresolvedReason::RecursionDepthLimit);
        }

        Resolved {
            target,
            display,
            op,
            elem_size,
            extended: ext,
            companions,
            companion_join,
        }
    }

    /// The 1-CFA specialization of the call of `callee_inst` at `site` and the specialization
    /// depth of the callee; none past the depth limits or the specializations of one node.
    fn specialize(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        callee_inst: Instance<'tcx>,
        callee_env: TypingEnv<'tcx>,
    ) -> (SpecContext<'tcx>, usize) {
        let none = (SpecContext::new(), site.spec_depth);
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
        let base_key = self.names.instance_key(callee_inst).key;
        let full_key = format!(
            "{base_key}{}",
            format_spec_suffix(self.tcx, &candidate_spec)
        );
        let already_exists = self.graph.get_node_by_key(&full_key).is_some();
        let count = self.spec_counts.get(&base_key).copied().unwrap_or(0);
        if !already_exists && count >= MAX_SPECS_PER_NODE {
            return none;
        }
        if !already_exists {
            self.spec_counts.insert(base_key, count + 1);
        }
        (candidate_spec, site.spec_depth + 1)
    }
}
