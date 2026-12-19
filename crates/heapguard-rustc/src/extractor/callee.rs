//! The rules that give the effects of a callee without a walk of its body: the user's trust
//! (`--assume-alloc-free`), a model, the summary of another crate, or an allocation-free
//! function. The node of an instance ([`register_instance`]) and the call of a trait method
//! that no instance resolves ([`resolve_without_instance`]) read the same rules.
//!
//! [`register_instance`]: MirExtractor::register_instance
//! [`resolve_without_instance`]: MirExtractor::resolve_without_instance

use super::MirExtractor;
use super::in_place::InPlaceItems;
use crate::identity::NameSource;
use crate::identity::ids::item_id;
use crate::models::call_type_context;
use crate::rules::RuleCallee;
use crate::rustc_util::{SysrootCrate, apply_cached_summary};
use crate::span::to_source_span;
use heapguard_analysis::{FrameName, InstanceId, LocalExtendedFact, NameId, NodeId, WitnessFrame};
use heapguard_models::{
    AllocatorTerminal, CEffect, CFunction, CallTypeContext, EffectSummary, ExtendedEffects, Model,
    ModelLookup, SemanticModel,
};
use heapguard_report::{CachedCondition, CachedFunctionSummary};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{CrateNum, LOCAL_CRATE};
use rustc_middle::middle::codegen_fn_attrs::{CodegenFnAttrFlags, CodegenFnAttrs};
use rustc_middle::ty::{Instance, TypeVisitableExt, TypingEnv};

/// A callee and the names that the rules of [`MirExtractor::bodyless`] read.
pub(super) struct Callee<'tcx> {
    /// The instance of the callee: the resolved one, or for a trait method that no instance
    /// resolves, the item of the trait method with the arguments of the call.
    instance: Instance<'tcx>,
    /// The typing environment of `instance`.
    typing_env: TypingEnv<'tcx>,
    /// The node of the callee.
    id: InstanceId,
    /// The name of the callee in witnesses.
    pub(super) name: NameId,
    /// The attributes of the function: its link symbol and `#[cold]`.
    attrs: &'tcx CodegenFnAttrs,
    /// The sysroot crate of the function.
    sysroot: Option<SysrootCrate>,
    /// The function is a foreign item (`extern "C"`).
    pub(super) is_foreign: bool,
    /// The function of a C library that the foreign item links to
    /// ([`ModelIndex::c_library_function`](crate::models::ModelIndex::c_library_function)).
    c_function: Option<&'static CFunction>,
    /// The auxiliary effects of the call itself: atomics, locks, blocking, panics, I/O, FFI, the
    /// allocations of a foreign allocator
    /// ([`ModelIndex::extended`](crate::models::ModelIndex::extended)).
    pub(super) extended: ExtendedEffects,
}

impl<'tcx> Callee<'tcx> {
    /// The callee as the rules of the user name it.
    fn rule_callee(&self) -> RuleCallee<'tcx> {
        RuleCallee {
            def_id: self.instance.def_id(),
            instance: Some(self.instance),
            link_symbol: self.attrs.symbol_name,
        }
    }

    /// The instance has type or const arguments.
    pub(super) fn is_generic(&self) -> bool {
        let args = self.instance.args;
        args.types().next().is_some() || args.consts().next().is_some()
    }
}

/// The rule that gives the effects of a callee without a walk of its body.
#[expect(
    clippy::large_enum_variant,
    reason = "`bodyless` returns it and `apply_bodyless` consumes it at once; no collection holds \
              one, and a box would allocate for each modeled callee"
)]
pub(super) enum Bodyless<'cfg> {
    /// It does not allocate: the user trusts it, or it is a constructor, an allocation-free
    /// function of the standard library, or a function of a C library that uses no heap or
    /// allocates from a foreign allocator.
    Free,
    /// A model describes it under the facts of the call.
    Modeled(ModelLookup, CallTypeContext),
    /// The summary of another crate gives its effects; its conditions refer to the conditions
    /// of the summaries of that crate.
    Cached(&'cfg CachedFunctionSummary, &'cfg [CachedCondition]),
}

/// The summaries of other crates that may stand for a callee.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Summaries {
    /// None: a local function, or a trait method that no instance resolves, which an
    /// implementation may override.
    None,
    /// Those of an instance of a function of another crate: none for a 1-CFA specialization
    /// (`specialized`) with MIR, which the walk enters; only the summary of the instance itself
    /// for a generic function with MIR, whose summary under its path is the polymorphic one,
    /// which a walk of the instance's body makes precise; else also that of the function, whose
    /// conditions the instance settles.
    Instance {
        /// The node of the instance is a 1-CFA specialization.
        specialized: bool,
    },
}

impl<'cfg, 'tcx> MirExtractor<'cfg, 'tcx> {
    /// The callee `instance` under `typing_env`, whose node is `id`.
    pub(super) fn callee(
        &mut self,
        instance: Instance<'tcx>,
        typing_env: TypingEnv<'tcx>,
        id: InstanceId,
    ) -> Callee<'tcx> {
        let def_id = instance.def_id();
        let is_foreign = self.tcx.is_foreign_item(def_id);
        let mut extended = self.models.extended(def_id);
        let mut c_function = None;
        if is_foreign {
            extended |= ExtendedEffects::FFI;
            c_function = self.models.c_library_function(def_id);
            if c_function.is_some_and(|f| matches!(f.effect, CEffect::ForeignAllocator(_))) {
                extended |= ExtendedEffects::FOREIGN_ALLOC;
            }
        }
        Callee {
            instance,
            typing_env,
            id,
            name: self.intern(NameSource::Instance(instance)),
            extended,
            attrs: self.tcx.codegen_fn_attrs(def_id),
            sysroot: SysrootCrate::of(self.tcx, def_id.krate),
            is_foreign,
            c_function,
        }
    }

    /// The rule that gives the effects of `callee` without a walk of its body, of the first that
    /// does: the user's trust overrides the models, a model overrides a summary of `summaries`,
    /// then come the allocation-free functions, and last the functions of C libraries
    /// ([`CFunction::terminal`] for one that uses the heap).
    pub(super) fn bodyless(
        &self,
        callee: &Callee<'tcx>,
        summaries: Summaries,
    ) -> Option<Bodyless<'cfg>> {
        if self.assume.has_callee_rules()
            && self
                .assume
                .trusts_callee(self.tcx, &self.printer, callee.rule_callee())
        {
            return Some(Bodyless::Free);
        }
        if let Some(modeled) = self.modeled(callee) {
            return Some(modeled);
        }
        if let Some((summary, conditions)) = self.cached_summary(callee, summaries) {
            return Some(Bodyless::Cached(summary, conditions));
        }
        let def_id = callee.instance.def_id();
        if matches!(self.tcx.def_kind(def_id), DefKind::Ctor(..))
            || self.models.is_pure(callee.instance)
        {
            return Some(Bodyless::Free);
        }
        let terminal = callee.c_function?.terminal();
        Some(terminal.map_or(Bodyless::Free, |terminal| {
            Bodyless::Modeled(ModelLookup::Terminal(terminal), CallTypeContext::default())
        }))
    }

    /// The model of `callee`, in the order of 0.1.4: an allocator shim (`__rust_alloc`), a
    /// function that the user names as an allocator, then the other models. `None` also for a
    /// semantic model that sends the call on ([`SemanticModel::evaluate`]).
    fn modeled(&self, callee: &Callee<'tcx>) -> Option<Bodyless<'cfg>> {
        let model = self.models.model(callee.instance);
        let terminal = |kind, name, effect| {
            Bodyless::Modeled(
                ModelLookup::Terminal(AllocatorTerminal::definite(kind, name, effect)),
                CallTypeContext::default(),
            )
        };
        if let Some(Model::Terminal { kind, name, effect }) = model
            && model.is_some_and(Model::is_allocator_shim)
        {
            return Some(terminal(kind, name, effect));
        }
        if let Some(custom) =
            self.allocators
                .terminal(self.tcx, &self.printer, callee.rule_callee())
        {
            return Some(Bodyless::Modeled(
                ModelLookup::Terminal(custom),
                CallTypeContext::default(),
            ));
        }
        match model? {
            Model::Terminal { kind, name, effect } => Some(terminal(kind, name, effect)),
            Model::Semantic(model) => {
                let type_ctx = self.call_type_context(callee, model);
                let summary = model.evaluate(&type_ctx)?;
                Some(Bodyless::Modeled(ModelLookup::Semantic(summary), type_ctx))
            }
            _ => None,
        }
    }

    /// The facts of the call of `callee` that `model` reads. A function outside the standard
    /// library (`hashbrown`, `proc_macro`) gets none.
    fn call_type_context(&self, callee: &Callee<'tcx>, model: SemanticModel) -> CallTypeContext {
        if !callee.sysroot.is_some_and(SysrootCrate::is_stdlib) {
            return CallTypeContext::default();
        }
        call_type_context(
            self.tcx,
            &self.printer,
            callee.typing_env,
            callee.instance,
            model,
            || {
                self.in_place_items
                    .get_or_init(|| InPlaceItems::find(self.tcx))
                    .as_ref()?
                    .facts(self.tcx, callee.typing_env, callee.instance)
            },
        )
    }

    /// The summary of `summaries` in the cache of the crate of `callee` that stands for it: that
    /// of its function, else of its instance, or that of its instance alone for a generic
    /// function with MIR; with the conditions of that cache, to which its conditions refer.
    fn cached_summary(
        &self,
        callee: &Callee<'tcx>,
        summaries: Summaries,
    ) -> Option<(&'cfg CachedFunctionSummary, &'cfg [CachedCondition])> {
        let Summaries::Instance { specialized } = summaries else {
            return None;
        };
        let def_id = callee.instance.def_id();
        let item = item_id(self.tcx, def_id);
        let cache = self.summaries.of_crate(item.crate_id())?;
        let crate_summaries = &cache.summaries;
        let mir_available = self.tcx.is_mir_available(def_id);
        if specialized && mir_available {
            return None;
        }
        let by_instance = crate_summaries.get(&callee.id);
        let summary = if mir_available && callee.is_generic() {
            by_instance
        } else {
            crate_summaries
                .get(&InstanceId::of_item(item))
                .or(by_instance)
        }?;
        Some((summary, &cache.conditions))
    }

    /// The node of `callee`, a local root when `is_local`, with the facts of its function.
    pub(super) fn insert_callee_node(&mut self, callee: &Callee<'tcx>, is_local: bool) -> NodeId {
        let def_id = callee.instance.def_id();
        let span = to_source_span(self.tcx, self.tcx.def_span(def_id));
        let is_generic = callee.is_generic();
        let is_cold = callee.attrs.flags.contains(CodegenFnAttrFlags::COLD)
            && self.honors_cold_hints(def_id.krate);
        let item = item_id(self.tcx, def_id);
        let node_id = self
            .graph
            .get_or_insert_node(callee.id, callee.name, Some(item), is_local);
        let node = self.graph.node_mut(node_id);
        node.span = span;
        node.is_generic = is_generic;
        node.is_polymorphic = callee.instance.args.has_non_region_param();
        node.local_extended = callee.extended;
        node.is_cold = is_cold;
        if let Some(CFunction {
            effect: CEffect::ForeignAllocator(allocator),
            ..
        }) = callee.c_function
        {
            // The witness of the allocation ends in the allocator that the function allocates
            // from.
            let frame = FrameName::Fn(
                self.graph
                    .names
                    .intern_owned(&format!("{allocator} (foreign allocator)")),
            );
            self.graph.node_mut(node_id).local_extended_facts = vec![LocalExtendedFact {
                effect: ExtendedEffects::FOREIGN_ALLOC,
                head_span: None,
                witness_tail: vec![WitnessFrame::named(frame)],
                call_edges: 0,
                cold: false,
            }];
        }
        node_id
    }

    /// Whether the `#[cold]` functions and the `core::hint::cold_path()` branches of the crate
    /// `krate` are cold: those of a crate of the workspace, where the user marks the paths that a
    /// hot-path gate leaves out. Those of the dependencies and of the standard library only weigh
    /// branches for the optimizer, hashbrown's `#[cold]` growth of every hash table among them, so
    /// their calls are cold only on the way to a panic or an `Err` return ([`crate::cold`]).
    pub(super) fn honors_cold_hints(&self, krate: CrateNum) -> bool {
        if krate == LOCAL_CRATE {
            self.local_in_workspace
        } else {
            self.summaries.is_workspace_crate(krate)
        }
    }

    /// Gives the node `node_id` the effects of `rule`. The conditions of a summary of another
    /// crate wait for the walk to settle them ([`MirExtractor::settle_conditions`]).
    pub(super) fn apply_bodyless(&mut self, node_id: NodeId, rule: Bodyless<'cfg>) {
        match rule {
            Bodyless::Free => {
                let node = self.graph.node_mut(node_id);
                node.is_model_derived = true;
                node.local_effects = EffectSummary::bottom();
            }
            Bodyless::Modeled(lookup, type_ctx) => {
                self.apply_model_lookup(node_id, lookup, &type_ctx);
            }
            Bodyless::Cached(summary, conditions) => {
                apply_cached_summary(&mut self.graph, node_id, summary);
                if !summary.conditions.is_empty() {
                    self.pending_settles.insert(node_id, (summary, conditions));
                }
            }
        }
    }
}
