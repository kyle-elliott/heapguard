//! The resolution of the callee of a call terminator: direct calls, function pointers with a
//! known provenance, `dyn Trait` calls that devirtualize or that class hierarchy analysis
//! closes, and the calls that stay unresolved.

use super::MirExtractor;
use super::facts::{
    CompanionCall, build_call_type_context, is_known_pure_stdlib, modeled_companion_callees,
    peel_refs_and_box,
};
use crate::cha::{MAX_WORKSPACE_CHA_TARGETS, canonical_def_key, resolve_local_cha_targets};
use crate::indirect::{
    LocalIndirectFacts, MAX_SPEC_DEPTH, MAX_SPECS_PER_NODE, SpecCall, SpecContext,
    build_call_spec_context, extract_const_provenance_facts, filter_compatible_fn_targets,
    format_spec_suffix,
};
use heapguard_analysis::{CallTarget, LocalEffectFact, NodeId};
use heapguard_models::{
    AbstractPredicate, AbstractSize, AllocationKind, CallTypeContext, CollectionOp,
    ExtendedEffects, UnresolvedReason, classify_extended_effects,
};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::DefId;
use rustc_middle::mir::{Body, Operand};
use rustc_middle::ty::{
    self, GenericArgs, Instance, InstanceKind, Ty, TyKind, TypeVisitableExt, TypingEnv,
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
    /// Callbacks, iterator steps, or element clones invoked by a modeled call whose own summary
    /// is allocation-free or shrink-only.
    pub(super) immediate_companions: Vec<CompanionCall<'tcx>>,
    /// Callbacks or element clones to check if abstract interpretation proves the outer call
    /// allocation-free (`Vec::resize`, `Vec::resize_with`, `Vec::extend_from_slice`).
    pub(super) deferred_companions: Vec<CompanionCall<'tcx>>,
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
            immediate_companions: Vec::new(),
            deferred_companions: Vec::new(),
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
            immediate_companions: Vec::new(),
            deferred_companions: Vec::new(),
        })
    }
}

/// The typing environment of an instance: monomorphized when its arguments name no parameter.
fn instance_env<'tcx>(
    inst: Instance<'tcx>,
    caller_env: TypingEnv<'tcx>,
) -> (TypingEnv<'tcx>, bool) {
    if inst.args.has_param() {
        (caller_env, false)
    } else {
        (TypingEnv::fully_monomorphized(), true)
    }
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
        let func_ty = super::facts::instantiate_ty(self.tcx, site.caller, site.typing_env, raw_ty)
            .unwrap_or(raw_ty);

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
    fn resolve_fn_pointer(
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
                let (env, is_mono) = instance_env(*inst, site.typing_env);
                return self.finalize_resolved_instance(site, *inst, env, is_mono);
            }
            Some(matched @ [_, _, ..]) => {
                let (targets, extended) = self.resolve_each(
                    site,
                    matched
                        .iter()
                        .map(|&inst| (inst, instance_env(inst, site.typing_env))),
                );
                // A table of more than one entry stays indirect even when they share a node.
                if !targets.is_empty() {
                    return Resolved {
                        target: CallTarget::Indirect(targets),
                        display: "fn_ptr_table".to_owned(),
                        op: None,
                        elem_size: AbstractSize::Unknown,
                        extended,
                        immediate_companions: Vec::new(),
                        deferred_companions: Vec::new(),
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
        let callee_is_monomorphic = !callee_args.has_param();
        let resolve_env = if callee_is_monomorphic {
            TypingEnv::fully_monomorphized()
        } else {
            site.typing_env
        };

        match Instance::try_resolve(self.tcx, resolve_env, callee_def_id, callee_args) {
            Ok(Some(callee_inst)) if matches!(callee_inst.def, InstanceKind::Virtual(..)) => {
                self.resolve_virtual(site, callee_def_id, callee_args)
            }
            // `<fn(..) as FnOnce>::call_once(f, args)`: a call through the pointer `f`.
            Ok(Some(callee_inst))
                if let InstanceKind::Shim(ty::ShimKind::FnPtr(_, self_ty)) = callee_inst.def
                    && self_ty.is_fn_ptr()
                    && let Some(receiver) = site.args.first() =>
            {
                self.resolve_fn_pointer(site, &receiver.node, self_ty)
            }
            Ok(Some(callee_inst)) => self.finalize_resolved_instance(
                site,
                callee_inst,
                resolve_env,
                callee_is_monomorphic,
            ),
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

        let receiver_types = site.args.first().and_then(|a| match &a.node {
            Operand::Copy(p) | Operand::Move(p) if p.projection.is_empty() => {
                site.facts.get_unsize_set(p.local)
            }
            _ => None,
        });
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
            if concrete_inner.has_param() {
                return None;
            }
            let new_args = self.tcx.mk_args_from_iter(
                std::iter::once(ty::GenericArg::from(concrete_inner))
                    .chain(callee_args.iter().skip(1)),
            );
            match Instance::try_resolve(
                self.tcx,
                TypingEnv::fully_monomorphized(),
                callee_def_id,
                new_args,
            ) {
                Ok(Some(devirt_inst)) if !matches!(devirt_inst.def, InstanceKind::Virtual(..)) => {
                    if !resolved_insts.contains(&devirt_inst) {
                        resolved_insts.push(devirt_inst);
                    }
                }
                _ => return None,
            }
        }
        if let [devirt_inst] = resolved_insts.as_slice()
            && concrete_tys.len() == 1
        {
            return Some(self.finalize_resolved_instance(
                site,
                *devirt_inst,
                TypingEnv::fully_monomorphized(),
                true,
            ));
        }
        let (targets, extended) = self.resolve_each(
            site,
            resolved_insts
                .into_iter()
                .map(|inst| (inst, (TypingEnv::fully_monomorphized(), true))),
        );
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
        let def_path = self.names.def_path(callee_def_id);
        let ext = classify_extended_effects(&def_path, self.tcx.is_foreign_item(callee_def_id));
        if let Some(sem) = self
            .models
            .match_stdlib_model(&def_path, &CallTypeContext::default())
        {
            let key = self.names.with_args(callee_def_id, callee_args);
            let node_id =
                self.graph
                    .get_or_insert_node(key, def_path.clone(), def_path.clone(), false);
            let node = self.graph.node_mut(node_id);
            node.is_model_derived = true;
            node.local_effects = sem.effects;
            node.local_extended |= ext;
            if !sem.effects.is_allocation_free() {
                node.local_fact = Some(LocalEffectFact {
                    kind: sem.kind,
                    size: sem.size.clone(),
                    predicate: sem.predicate,
                    witness_tail: sem.witness_tail,
                });
            }
            return Resolved {
                target: CallTarget::Direct(node_id),
                display: def_path,
                op: Some(sem.op),
                elem_size: sem.size,
                extended: ext,
                immediate_companions: Vec::new(),
                deferred_companions: Vec::new(),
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
        self.unresolved_virtual_methods
            .insert(canonical_def_key(self.tcx, callee_def_id));
        let display = if is_dyn {
            def_path
        } else {
            self.names.with_args(callee_def_id, callee_args)
        };
        Resolved::unresolved(reason, display, ext)
    }

    /// Resolves each instance at `site`: the distinct direct targets and the joined auxiliary
    /// effects.
    fn resolve_each(
        &mut self,
        site: &CallSite<'_, 'tcx>,
        instances: impl IntoIterator<Item = (Instance<'tcx>, (TypingEnv<'tcx>, bool))>,
    ) -> (Vec<NodeId>, ExtendedEffects) {
        let mut targets = Vec::new();
        let mut extended = ExtendedEffects::empty();
        for (inst, (env, is_mono)) in instances {
            let resolved = self.finalize_resolved_instance(site, inst, env, is_mono);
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
    /// and through the workspace index of `--closed-world`.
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
                cha_targets
                    .into_iter()
                    .map(|(inst, env, is_mono)| (inst, (env, is_mono))),
            );
            if let Some(resolved) = Resolved::of_targets(targets, virt_path, extended) {
                return Some(resolved);
            }
        }

        let trait_method_key = canonical_def_key(self.tcx, callee_def_id);
        let cha_entries = self
            .cha_index
            .and_then(|idx| idx.lookup(&trait_method_key, virt_path))
            .filter(|entries| entries.len() <= MAX_WORKSPACE_CHA_TARGETS)?;

        let mut targets = Vec::with_capacity(cha_entries.len());
        let mut extended = ExtendedEffects::empty();
        let mut cha_key = String::new();
        for entry in cha_entries {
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
                let summary = &entry.summary;
                let node = self.graph.node_mut(nid);
                node.is_model_derived = true;
                node.local_effects = summary.effects;
                node.local_extended |= summary.extended_effects;
                if !summary.effects.is_allocation_free() {
                    node.local_fact = Some(LocalEffectFact {
                        kind: if summary.effects.may.is_empty() && summary.effects.incomplete {
                            AllocationKind::Unknown
                        } else if summary.call_edges > 0 {
                            AllocationKind::Transitive
                        } else {
                            AllocationKind::Conditional
                        },
                        size: AbstractSize::Unknown,
                        predicate: AbstractPredicate::Unknown,
                        witness_tail: summary.witness_frames.clone(),
                    });
                }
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
        resolve_env: TypingEnv<'tcx>,
        callee_is_monomorphic: bool,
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

        let def_id = callee_inst.def_id();
        let def_path = self.names.model_path(def_id);
        let ext = classify_extended_effects(&def_path, self.tcx.is_foreign_item(def_id));
        let in_std = matches!(
            self.tcx.crate_name(def_id.krate).as_str(),
            "core" | "alloc" | "std"
        );

        let (op, elem_size) = if in_std {
            let type_ctx = build_call_type_context(self.tcx, &self.names, resolve_env, callee_inst);
            let elem_size = match (type_ctx.is_elem_zst, type_ctx.elem_size) {
                (Some(true), _) => AbstractSize::Zero,
                (_, Some(b)) => AbstractSize::from_bytes(b),
                _ => AbstractSize::Unknown,
            };
            let op = self
                .models
                .match_stdlib_model(&def_path, &type_ctx)
                .map(|m| m.op);
            (op, elem_size)
        } else {
            (None, AbstractSize::Unknown)
        };

        // Keep `callee_inst.args` paired with the exact `ParamEnv` its generic/const
        // parameters belong to (`fully_monomorphized` if monomorphic, otherwise `resolve_env`
        // from the caller — never the callee's own ParamEnv which would have mismatched
        // `BoundConst`/param indices!).
        let callee_env = if callee_is_monomorphic {
            TypingEnv::fully_monomorphized()
        } else {
            resolve_env
        };

        let (spec_ctx, next_spec_depth) = self.specialize(site, callee_inst, callee_env);
        let is_local = callee_inst.def_id().is_local();
        let callee_node = self.register_instance(callee_inst, resolve_env, is_local, &spec_ctx);
        let display = self.graph.node(callee_node).display_name.clone();

        let mut immediate_companions = Vec::new();
        let mut deferred_companions = Vec::new();
        let mut target = CallTarget::Direct(callee_node);
        if self.graph.node(callee_node).is_model_derived {
            if op.is_some() {
                let norm = heapguard_models::normalize_def_path_cow(&def_path);
                let effects = self.graph.node(callee_node).local_effects;
                if effects.is_allocation_free() || !effects.may_allocate() {
                    immediate_companions =
                        modeled_companion_callees(self.tcx, resolve_env, callee_inst, &norm);
                } else if matches!(
                    op,
                    Some(CollectionOp::VecResize | CollectionOp::VecExtendFromSlice)
                ) {
                    deferred_companions =
                        modeled_companion_callees(self.tcx, resolve_env, callee_inst, &norm);
                }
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
            immediate_companions,
            deferred_companions,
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
        let base_key = self.names.instance_key(callee_inst);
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
