//! The conditions of polymorphic bodies: the calls through their type parameters that only an
//! instance resolves, which the walk makes [`CallTarget::Condition`]s of the caller; and their
//! settlement in an instance of another crate's function whose summary has them
//! ([`MirExtractor::settle_conditions`]): each condition, instantiated with the arguments of the
//! instance, becomes a call of the instance, which [`MirExtractor::record_bodyless_call`] records
//! as the calls of the polymorphic shims are ([`super::shims`]).

use super::chain::CallChain;
use super::facts::CompanionCallee;
use super::resolve::{CallSite, CompanionJoin, Resolved};
use super::{MirExtractor, WorkItem};
use crate::identity::NameSource;
use crate::identity::expr::{Instantiated, NoExpr, condition_expr, instantiate_condition};
use crate::identity::ids::{self, item_id};
use crate::indirect::{
    LocalIndirectFacts, ParamSpec, SpecContext, argument_fns, argument_placeholders,
    keeps_condition_argument,
};
use crate::rustc_util::{fold_cached_conditions, instantiated_fn_sig, resolve_env};
use heapguard_analysis::{
    ArgValue, CallTarget, Condition, ConditionExpr, ConditionKind, InstanceId, NameId, NodeId,
    SourceSpan, ValueExpr, WitnessFrame,
};
use heapguard_models::{ExtendedEffects, UnresolvedReason};
use heapguard_report::{CachedCondition, CachedConditionSite, CachedFunctionSummary};
use rustc_attr_ir::LangItem;
use rustc_hash::FxHashSet;
use rustc_hir::def_id::DefId;
use rustc_middle::ty::{
    GenericArg, GenericArgs, Instance, Ty, TyKind, TypeVisitableExt, TypingEnv, Unnormalized,
};
use rustc_span::DUMMY_SP;

/// Where a call of a node without MIR is: a condition settled in the summary that has it, or a
/// call of a shim.
pub(super) struct BodylessSite {
    /// The location of the call: of the first call of the path of the summary to the condition.
    pub(super) span: SourceSpan,
    /// The frames of the summary between the instance and the call.
    pub(super) frames: Option<Box<[WitnessFrame]>>,
    /// Only cold paths reach the call.
    pub(super) cold: bool,
    /// Every normal execution of the node reaches the call.
    pub(super) must: bool,
}

impl<'tcx> MirExtractor<'_, 'tcx> {
    /// The call of the trait method `method` with the arguments `args`, named `name`, which no
    /// instance resolves while they hold type parameters: a condition of the caller, or an
    /// unknown (`condition limit reached`) when its types are too large for one. A call that
    /// passes the values `values` of placeholders is a condition of its own, which a caller
    /// settles with what it passes ([`ConditionExpr::values`]).
    pub(super) fn condition_of_trait_method(
        &mut self,
        method: DefId,
        args: GenericArgs<'tcx>,
        values: Vec<ArgValue>,
        name: NameId,
        extended: ExtendedEffects,
    ) -> Resolved<'tcx> {
        let base = ids::instance_id(self.tcx, Instance::new_raw(method, args));
        let id = if values.is_empty() {
            base
        } else {
            ids::with_values(base, &values)
        };
        if let Some(existing) = self.graph.conditions.id_of(id) {
            return Resolved::condition(existing, name, extended);
        }
        let kind = ConditionKind::TraitMethod(item_id(self.tcx, method));
        let expr = match condition_expr(self.tcx, kind, args) {
            Ok(expr) => Some(ConditionExpr { values, ..expr }),
            Err(NoExpr::Outside) => None,
            Err(NoExpr::TooLarge) => {
                return Resolved::unresolved(UnresolvedReason::ConditionLimit, name, extended);
            }
        };
        let trait_method = self.intern(NameSource::Item(method));
        let on = args
            .types()
            .next()
            .map_or(name, |self_ty| self.intern(NameSource::Type(self_ty)));
        let condition = self.graph.conditions.intern(id, || Condition {
            id,
            kind,
            name,
            trait_method: Some(trait_method),
            on,
            expr,
        });
        Resolved::condition(condition, name, extended)
    }

    /// The call through the function pointers of parameter `param` (the index of its MIR local)
    /// of the function whose placeholder `placeholder` is ([`argument_placeholders`]): a condition
    /// of that function, which each of its calls settles with the functions that it passes.
    ///
    /// [`argument_placeholders`]: crate::indirect::argument_placeholders
    pub(super) fn condition_of_argument(
        &mut self,
        placeholder: Instance<'tcx>,
        param: usize,
    ) -> Resolved<'tcx> {
        let id = ids::fn_value(self.tcx, placeholder);
        let extended = ExtendedEffects::empty();
        let name = self
            .graph
            .names
            .intern_owned(&format!("fn_ptr of argument {param}"));
        if let Some(existing) = self.graph.conditions.id_of(id) {
            return Resolved::condition(existing, name, extended);
        }
        let Ok(index) = u32::try_from(param - 1) else {
            return Resolved::unresolved(UnresolvedReason::FunctionPointer, name, extended);
        };
        let kind = ConditionKind::Argument(index);
        let condition = self.graph.conditions.intern(id, || Condition {
            id,
            kind,
            name,
            trait_method: None,
            on: name,
            expr: Some(ConditionExpr {
                kind,
                args: Vec::new(),
                values: Vec::new(),
            }),
        });
        Resolved::condition(condition, name, extended)
    }

    /// The values of the placeholders that the call at `site` passes in its arguments
    /// ([`ConditionExpr::values`]): an argument that holds exactly one placeholder.
    pub(super) fn call_values(&self, site: &CallSite<'_, 'tcx>) -> Vec<ArgValue> {
        site.args
            .iter()
            .enumerate()
            .filter_map(|(index, arg)| {
                let fns = argument_fns(
                    self.tcx,
                    (site.caller, site.typing_env),
                    &arg.node,
                    site.facts,
                    site.span,
                )?;
                let [inst] = fns.as_slice() else {
                    return None;
                };
                let (value, _) = self.indirect_index.symbolic_returns.value_expr(*inst)?;
                Some(ArgValue {
                    param: u32::try_from(index + 1).ok()?,
                    value,
                })
            })
            .collect()
    }

    /// The values that the call at `site` passes to the arguments of `callee_inst`, a function of
    /// another crate without MIR, whose summary has conditions that read them
    /// ([`ConditionExpr::argument_indices`]): the functions of each, when they are known.
    pub(super) fn summary_argument_spec(
        &self,
        site: &CallSite<'_, 'tcx>,
        callee_inst: Instance<'tcx>,
    ) -> SpecContext<'tcx> {
        let mut spec = SpecContext::new();
        let crate_id = self
            .tcx
            .stable_crate_id(callee_inst.def_id().krate)
            .as_u64();
        let Some(argument_nodes) = self.summaries.argument_nodes(crate_id) else {
            return spec;
        };
        let id = InstanceId::of_item(item_id(self.tcx, callee_inst.def_id()));
        if !argument_nodes.contains(&id) {
            return spec;
        }
        let Some(cache) = self.summaries.of_crate(crate_id) else {
            return spec;
        };
        let Some(summary) = cache.summaries.get(&id) else {
            return spec;
        };
        let indices = summary.conditions.iter().flat_map(|site_condition| {
            cache
                .conditions
                .get(site_condition.condition as usize)
                .and_then(|condition| condition.expr.as_ref())
                .into_iter()
                .flat_map(ConditionExpr::argument_indices)
        });
        for index in indices {
            let param = index as usize + 1;
            if spec.iter().any(|&(known, _)| known == param) {
                continue;
            }
            if let Some(arg) = site.args.get(index as usize)
                && let Some(fns) = argument_fns(
                    self.tcx,
                    (site.caller, site.typing_env),
                    &arg.node,
                    site.facts,
                    site.span,
                )
            {
                spec.push((param, ParamSpec::ConstFns(fns)));
            }
        }
        spec.sort_unstable_by_key(|&(param, _)| param);
        spec
    }

    /// Registers and walks the node of the function `instance`, whose node is `node_id`, with the
    /// calls through the function pointers of its arguments as conditions
    /// ([`FunctionNode::argument_node`](heapguard_analysis::FunctionNode::argument_node)), when an argument may hold a function pointer that the
    /// caller chooses: a placeholder stands for the value of each such argument
    /// ([`argument_placeholders`]).
    pub(super) fn register_argument_node(
        &mut self,
        node_id: NodeId,
        instance: Instance<'tcx>,
        typing_env: TypingEnv<'tcx>,
    ) {
        let spec = argument_placeholders(self.tcx, instance, typing_env, &self.indirect_index);
        if spec.is_empty() {
            return;
        }
        let base = ids::with_env(self.tcx, instance, typing_env.param_env);
        let id = ids::specialized(self.tcx, base, &spec);
        let argument_node = self.register_instance(instance, typing_env, true, Some((id, &spec)));
        self.graph.node_mut(argument_node).is_polymorphic = true;
        self.graph.node_mut(node_id).argument_node = Some(argument_node);
        self.enqueue(
            argument_node,
            instance,
            typing_env,
            CallChain::root(instance),
            spec,
            0,
        );
    }

    /// The monomorphic instances of other crates' generic functions that the walk entered or
    /// that a summary describes, of those whose cached polymorphic summary (under the canonical
    /// path of the function, in the cache of its crate) has conditions.
    pub(super) fn conditional_instances(&self) -> Vec<NodeId> {
        self.generic_instances
            .iter()
            .copied()
            .filter(|&node_id| {
                let node = self.graph.node(node_id);
                !node.is_local
                    && !node.is_polymorphic
                    && node
                        .item
                        .and_then(|item| {
                            self.summaries
                                .workspace_summary(item.crate_id(), InstanceId::of_item(item))
                        })
                        .is_some_and(|body| !body.conditions.is_empty())
            })
            .collect()
    }

    /// The drop of a value of `ty`, whose destructor a type parameter decides (`drop(T)`): a
    /// condition of the caller, or an unknown (`condition limit reached`) when `ty` is too large
    /// for one. The drop of an array or a slice is the drop of each element, so its condition is
    /// that of an element of a type parameter: `drop_in_place::<[T]>` of an inlined `Vec::clear`
    /// and the `Drop` of a `Vec<T>` both oblige an instance to `drop(T)`.
    pub(super) fn condition_of_drop(&mut self, mut ty: Ty<'tcx>) -> Resolved<'tcx> {
        while let TyKind::Array(elem, _) | TyKind::Slice(elem) = *ty.kind()
            && elem.has_non_region_param()
        {
            ty = elem;
        }
        let id = ids::drop_glue(self.tcx, ty);
        let name = self.intern(NameSource::DropOf(ty));
        let extended = ExtendedEffects::empty();
        if let Some(existing) = self.graph.conditions.id_of(id) {
            return Resolved::condition(existing, name, extended);
        }
        let expr = match condition_expr(self.tcx, ConditionKind::Drop, [GenericArg::from(ty)]) {
            Ok(expr) => Some(expr),
            Err(NoExpr::Outside) => None,
            Err(NoExpr::TooLarge) => {
                return Resolved::unresolved(UnresolvedReason::ConditionLimit, name, extended);
            }
        };
        let on = self.intern(NameSource::Type(ty));
        let condition = self.graph.conditions.intern(id, || Condition {
            id,
            kind: ConditionKind::Drop,
            name,
            trait_method: None,
            on,
            expr,
        });
        Resolved::condition(condition, name, extended)
    }

    /// Settles the conditions of `summary`, the summary of another crate's function whose
    /// instance `item` is, with the arguments of the instance: each condition of `conditions`
    /// (the table of the summary's file) becomes the call that it makes in the instance, at the
    /// location of the first call of the summary's path to it, with the frames of the summary
    /// between them: an impl (walked, modeled or summarized), a condition of the instance while
    /// its arguments hold type parameters, or an unknown (`dyn`, function pointer, a condition
    /// that does not instantiate). The node then has the summary's own effects and these calls.
    pub(super) fn settle_conditions(
        &mut self,
        item: &WorkItem<'tcx>,
        summary: &CachedFunctionSummary,
        conditions: &[CachedCondition],
    ) {
        let node = item.node_id;
        let facts = LocalIndirectFacts::none();
        let site = CallSite {
            caller: item.instance,
            typing_env: item.typing_env,
            args: &[],
            facts: &facts,
            span: DUMMY_SP,
            chain: &item.chain,
            spec_depth: item.spec_depth,
            arg_values: None,
        };
        let unkept = self.unkept_values(item, summary, conditions);
        for cached in &summary.conditions {
            let at = self.settle_site(node, summary, cached);
            let condition = conditions.get(cached.condition as usize);
            if let Some(ConditionKind::Argument(index)) =
                condition.and_then(|condition| condition.expr.as_ref().map(|expr| expr.kind))
            {
                let resolved = self.settle_argument(item, &site, index, &unkept);
                self.record_bodyless_call(node, &site, resolved, &at, true, false);
                continue;
            }
            // The compiler aborts on a type that does not normalize (resolution and drop checks
            // normalize again): such a condition does not instantiate.
            let tcx = self.tcx;
            let instantiated = condition
                .and_then(|condition| condition.expr.as_ref())
                .and_then(|expr| {
                    instantiate_condition(tcx, self.printer.crates(), expr, item.instance.args)
                })
                .and_then(|instantiated| match instantiated {
                    Instantiated::TraitMethod(method, args) => tcx
                        .try_normalize_erasing_regions(item.typing_env, Unnormalized::new(args))
                        .ok()
                        .map(|args| Instantiated::TraitMethod(method, args)),
                    Instantiated::Drop(ty) => tcx
                        .try_normalize_erasing_regions(item.typing_env, Unnormalized::new(ty))
                        .ok()
                        .map(Instantiated::Drop),
                });
            match instantiated {
                Some(Instantiated::TraitMethod(method, args)) => {
                    // The functions that the instance passes in the arguments of the call.
                    let values = condition
                        .and_then(|condition| condition.expr.as_ref())
                        .filter(|expr| !expr.values.is_empty())
                        .map(|expr| self.settle_values(item, &expr.values, &unkept));
                    let site = CallSite {
                        arg_values: values.as_ref(),
                        ..site
                    };
                    let resolved = self.resolve_fn_def(&site, method, args);
                    self.record_bodyless_call(node, &site, resolved, &at, true, false);
                }
                // The drop glue in full, as the walk of an instance runs `drop_in_place`.
                Some(Instantiated::Drop(ty))
                    if cached.drop_glue
                        && let Some(drop_glue) = tcx.lang_items().get(LangItem::DropGlue) =>
                {
                    let resolved = self.resolve_fn_def(&site, drop_glue, tcx.mk_args(&[ty.into()]));
                    self.record_bodyless_call(node, &site, resolved, &at, true, false);
                }
                Some(Instantiated::Drop(ty)) => {
                    for target in self.drop_targets(&site, ty) {
                        self.record_bodyless_call(
                            node,
                            &site,
                            target.resolved,
                            &at,
                            target.definite,
                            target.glue,
                        );
                    }
                }
                None => {
                    let name = match condition {
                        Some(condition) => self.graph.names.intern_owned(&condition.text),
                        None => self.graph.names.intern_static("condition"),
                    };
                    let resolved = Resolved::unresolved(
                        UnresolvedReason::UninstantiableCondition,
                        name,
                        ExtendedEffects::empty(),
                    );
                    self.record_bodyless_call(node, &site, resolved, &at, true, false);
                }
            }
        }
        // The solver joins the settled calls to the summary's effects.
        self.graph.node_mut(node).is_model_derived = false;
    }

    /// The function pointers of the arguments of a call of a condition with the values `values`
    /// in the instance of `item`: those that the call of the instance passes in an argument of
    /// the function, which its specialization holds, and those that a call of another condition
    /// returns, from the MIR of the instance that settles it. A value that neither tells, or
    /// that a condition may change (`unkept`), has no entry, so the call through it stays
    /// unknown. The summary bounds how deep values nest.
    fn settle_values(
        &self,
        item: &WorkItem<'tcx>,
        values: &[ArgValue],
        unkept: &FxHashSet<ValueExpr>,
    ) -> SpecContext<'tcx> {
        values
            .iter()
            .filter(|value| !unkept.contains(&value.value))
            .filter_map(|value| {
                let fns = match &value.value {
                    ValueExpr::Argument(index) => {
                        item.spec_ctx.iter().find_map(|(param, spec)| match spec {
                            ParamSpec::ConstFns(fns) if *param == *index as usize + 1 => {
                                Some(fns.clone())
                            }
                            _ => None,
                        })?
                    }
                    ValueExpr::Return(expr) => {
                        let (callee, env, _) = self.settled_instance(item, expr)?;
                        let spec = self.settle_values(item, &expr.values, unkept);
                        LocalIndirectFacts::returned_by(
                            self.tcx,
                            &self.indirect_index,
                            (callee, env),
                            spec,
                        )?
                    }
                };
                Some((value.param as usize, ParamSpec::ConstFns(fns)))
            })
            .collect()
    }

    /// The instance that the call of the trait-method condition `expr` runs in the instance of
    /// `item`, with its typing environment and the trait method that it calls.
    fn settled_instance(
        &self,
        item: &WorkItem<'tcx>,
        expr: &ConditionExpr,
    ) -> Option<(Instance<'tcx>, TypingEnv<'tcx>, Instance<'tcx>)> {
        let tcx = self.tcx;
        let Some(Instantiated::TraitMethod(method, args)) =
            instantiate_condition(tcx, self.printer.crates(), expr, item.instance.args)
        else {
            return None;
        };
        let args = tcx
            .try_normalize_erasing_regions(item.typing_env, Unnormalized::new(args))
            .ok()?;
        let (env, _) = resolve_env(args, item.typing_env);
        let callee = Instance::try_resolve(tcx, env, method, args).ok()??;
        Some((callee, env, Instance::new_raw(method, args)))
    }

    /// The values that a call of a condition of `summary`, settled in the instance of `item`, may
    /// change ([`keeps_condition_argument`]): the summary's body borrowed them for the call, so
    /// another use of them may see other functions. They stay unknown for every condition.
    fn unkept_values(
        &self,
        item: &WorkItem<'tcx>,
        summary: &CachedFunctionSummary,
        conditions: &[CachedCondition],
    ) -> FxHashSet<ValueExpr> {
        let mut unkept = FxHashSet::default();
        for cached in &summary.conditions {
            let Some(expr) = conditions
                .get(cached.condition as usize)
                .and_then(|condition| condition.expr.as_ref())
                .filter(|expr| !expr.values.is_empty())
            else {
                continue;
            };
            let callee = self.settled_instance(item, expr);
            for value in &expr.values {
                let arg = value.param as usize - 1;
                let kept = callee.is_some_and(|(callee, env, method)| {
                    instantiated_fn_sig(self.tcx, method)
                        .inputs()
                        .get(arg)
                        .is_some_and(|&input| {
                            keeps_condition_argument(
                                self.tcx,
                                &self.indirect_index,
                                (callee, env),
                                input,
                                arg,
                            )
                        })
                });
                if !kept {
                    unkept.insert(value.value.clone());
                }
            }
        }
        unkept
    }

    /// The calls of the instance of `item` through the function pointers of its argument
    /// `index`: those of the functions of the value that the call passes there, which its
    /// specialization holds ([`MirExtractor::specialize`]); unknown without them.
    fn settle_argument(
        &mut self,
        item: &WorkItem<'tcx>,
        site: &CallSite<'_, 'tcx>,
        index: u32,
        unkept: &FxHashSet<ValueExpr>,
    ) -> Resolved<'tcx> {
        let fns = item
            .spec_ctx
            .iter()
            .find_map(|(param, value)| match value {
                ParamSpec::ConstFns(fns) if *param == index as usize + 1 => Some(fns.as_slice()),
                _ => None,
            })
            .filter(|_| !unkept.contains(&ValueExpr::Argument(index)));
        let index = index as usize;
        // The signature of the calls when the argument is a function pointer itself.
        let call_sig = instantiated_fn_sig(self.tcx, item.instance)
            .inputs()
            .get(index)
            .filter(|ty| ty.is_fn_ptr())
            .map(|ty| ty.fn_sig(self.tcx));
        self.resolve_fn_candidates(site, fns, call_sig)
    }

    /// Where the cached condition site `cached` of `summary`, the summary of the node `node`, is.
    fn settle_site(
        &mut self,
        node: NodeId,
        summary: &CachedFunctionSummary,
        cached: &CachedConditionSite,
    ) -> BodylessSite {
        let (head_span, frames) = summary.condition_witness_tail(cached, &mut self.graph.names);
        BodylessSite {
            span: head_span.unwrap_or_else(|| self.graph.node(node).span.clone()),
            frames: (!frames.is_empty()).then(|| frames.into_boxed_slice()),
            cold: cached.cold,
            must: cached.must,
        }
    }

    /// Records the call `resolved` of `node`, a node without MIR, at `at`, which runs whenever
    /// the site does when `definite` and is the drop glue of a value when `glue`, with the
    /// companion calls of its model; a call that the graph leaves out has only its auxiliary
    /// effects.
    pub(super) fn record_bodyless_call(
        &mut self,
        node: NodeId,
        site: &CallSite<'_, 'tcx>,
        resolved: Resolved<'tcx>,
        at: &BodylessSite,
        definite: bool,
        glue: bool,
    ) {
        let Some(name) = resolved.name else {
            self.merge_omitted_extended(node, resolved.extended);
            return;
        };
        let is_cold = at.cold || self.target_is_cold(&resolved.target);
        self.add_bodyless_edge(
            node,
            resolved.target,
            name,
            at,
            BodylessEdge {
                always_executed: definite && at.must,
                is_cold,
                is_drop: glue,
                is_unwind: false,
                unknowns_only: false,
                extended: resolved.extended,
                generic_target: resolved.generic_target,
                drop_glue: resolved.drop_glue,
            },
        );
        // Without abstract interpretation the buffer operation of the call is not proven free:
        // its allocation stands for that of its companions unless they join in full.
        for companion in &resolved.companions {
            let flags = BodylessEdge {
                always_executed: false,
                is_cold,
                is_drop: false,
                is_unwind: companion.unwind_only,
                unknowns_only: companion.join != CompanionJoin::Full,
                extended: ExtendedEffects::empty(),
                generic_target: false,
                drop_glue: false,
            };
            let companion_resolved = match companion.callee {
                CompanionCallee::Item(def_id, args) => self.resolve_fn_def(site, def_id, args),
                CompanionCallee::LazyStaticInit(init_ty) => {
                    self.resolve_lazy_static_init(site, init_ty)
                }
                // The function pointer is an argument of the call, which the summary does not
                // give.
                CompanionCallee::FnPointer(_) => Resolved::unresolved(
                    UnresolvedReason::FunctionPointer,
                    self.graph.names.intern_static("fn_ptr"),
                    ExtendedEffects::empty(),
                ),
                CompanionCallee::Drop(ty) => {
                    for target in self.drop_targets(site, ty) {
                        self.record_bodyless_companion(
                            node,
                            target.resolved,
                            at,
                            BodylessEdge {
                                is_drop: target.glue,
                                ..flags
                            },
                        );
                    }
                    continue;
                }
            };
            self.record_bodyless_companion(node, companion_resolved, at, flags);
        }
    }

    /// Adds the edge of the companion call `resolved` of `node`, a node without MIR, at `at` with
    /// `flags`; a call that the graph leaves out adds only its auxiliary effects.
    fn record_bodyless_companion(
        &mut self,
        node: NodeId,
        resolved: Resolved<'tcx>,
        at: &BodylessSite,
        flags: BodylessEdge,
    ) {
        let Some(name) = resolved.name else {
            self.merge_omitted_extended(node, resolved.extended);
            return;
        };
        let is_cold = flags.is_cold || self.target_is_cold(&resolved.target);
        self.add_bodyless_edge(
            node,
            resolved.target,
            name,
            at,
            BodylessEdge {
                is_cold,
                extended: resolved.extended,
                generic_target: resolved.generic_target,
                drop_glue: resolved.drop_glue,
                ..flags
            },
        );
    }

    /// Adds the edge of a call of `node`, a node without MIR, to `target`, named `name`, at `at`.
    fn add_bodyless_edge(
        &mut self,
        node: NodeId,
        target: CallTarget,
        name: NameId,
        at: &BodylessSite,
        flags: BodylessEdge,
    ) {
        let callee_name = target.frame(name);
        let edge_id = self.graph.add_edge(
            node,
            target,
            at.span.clone(),
            callee_name,
            flags.is_drop,
            flags.is_unwind,
        );
        let edge = self.graph.edge_mut(edge_id);
        edge.always_executed = flags.always_executed;
        edge.is_cold = flags.is_cold;
        edge.unknowns_only = flags.unknowns_only;
        edge.extended_effects |= flags.extended;
        edge.generic_target = flags.generic_target;
        edge.drop_glue = flags.drop_glue;
        edge.summary_frames.clone_from(&at.frames);
    }

    /// Makes the conditions of the summaries that the walk never settled unknowns of their
    /// nodes: instances that calls reached only past the recursion limit.
    pub(super) fn fold_unsettled_conditions(&mut self) {
        for (node, (summary, conditions)) in std::mem::take(&mut self.pending_settles) {
            fold_cached_conditions(
                &mut self.graph,
                node,
                summary,
                conditions,
                UnresolvedReason::RecursionLimit,
            );
        }
    }
}

/// The flags of the edge of a call of a node without MIR.
#[derive(Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors the independent boolean flags stored on `CallEdge`"
)]
struct BodylessEdge {
    always_executed: bool,
    is_cold: bool,
    is_drop: bool,
    is_unwind: bool,
    unknowns_only: bool,
    extended: ExtendedEffects,
    generic_target: bool,
    drop_glue: bool,
}
