//! The rules that give the effects of a callee without a walk of its body: the user's trust
//! (`--assume-alloc-free`), a model, the summary of another crate, or an allocation-free
//! function. The node of an instance ([`register_instance`]) and the call of a trait method
//! that no instance resolves ([`resolve_without_instance`]) read the same rules.
//!
//! [`register_instance`]: MirExtractor::register_instance
//! [`resolve_without_instance`]: MirExtractor::resolve_without_instance

use super::MirExtractor;
use super::facts::{build_call_type_context, is_known_pure_stdlib};
use super::in_place::{InPlaceItems, is_vec_collect};
use super::names::{InstanceKey, strip_global_alloc_suffix};
use crate::assume::CalleeNames;
use crate::rustc_util::{SysrootCrate, apply_cached_summary, canonical_def_key};
use crate::span::to_source_span;
use heapguard_analysis::NodeId;
use heapguard_models::{
    CallTypeContext, EffectSummary, ExtendedEffects, ModelLookup, TargetLibc,
    classify_extended_effects, has_dependency_models, is_pure_c_library_function,
    is_pure_foreign_function,
};
use heapguard_report::CachedFunctionSummary;
use rustc_abi::ExternAbi;
use rustc_hir::def::DefKind;
use rustc_middle::middle::codegen_fn_attrs::{CodegenFnAttrFlags, CodegenFnAttrs};
use rustc_middle::ty::{Instance, TyCtxt, TypeVisitableExt, TypingEnv};
use rustc_span::Symbol;
use rustc_target::spec::{Env, Os};

/// A callee and the names that the rules of [`MirExtractor::bodyless`] read.
pub(super) struct Callee<'tcx> {
    /// The instance of the callee: the resolved one, or for a trait method that no instance
    /// resolves, the item of the trait method with the arguments of the call.
    instance: Instance<'tcx>,
    /// The typing environment of `instance`.
    typing_env: TypingEnv<'tcx>,
    /// The key of the node of the callee, whose path is its name.
    key: InstanceKey,
    /// The name of the callee in witnesses: the path of `key` without the global allocator.
    pub(super) display: String,
    /// The path that the models and `--assume-alloc-free` read ([`Names::def_path`]).
    ///
    /// [`Names::def_path`]: super::names::Names::def_path
    pub(super) def_path: String,
    /// The key of the function in the summary caches ([`canonical_def_key`]).
    pub(super) cache_key: String,
    /// The attributes of the function: its link symbol and `#[cold]`.
    attrs: &'tcx CodegenFnAttrs,
    /// The sysroot crate of the function.
    sysroot: Option<SysrootCrate>,
    /// The function is a foreign item (`extern "C"`).
    pub(super) is_foreign: bool,
    /// The auxiliary effects of the call itself: atomics, locks, blocking, panics, I/O, FFI.
    pub(super) extended: ExtendedEffects,
}

impl Callee<'_> {
    /// The link symbol of the function (`#[no_mangle]`, `#[export_name]`), or of a foreign
    /// function, its `#[link_name]` or else its name: none for one that the compiler mangles
    /// (`#[rustc_std_internal_symbol]`).
    fn link_symbol(&self) -> Option<&str> {
        self.attrs.symbol_name.as_ref().map(Symbol::as_str)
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
    reason = "a rule lives on the stack from its lookup to its node; a box would allocate per call"
)]
pub(super) enum Bodyless<'cfg> {
    /// It does not allocate: the user trusts it, or it is a constructor, an allocation-free
    /// function of the standard library, or a pure foreign function.
    Free,
    /// A model describes it under the facts of the call.
    Modeled(ModelLookup, CallTypeContext),
    /// The summary of another crate gives its effects.
    Cached(&'cfg CachedFunctionSummary),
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
    /// where calls through its type parameters are unknown; else also that of the function.
    Instance {
        /// The node of the instance is a 1-CFA specialization.
        specialized: bool,
    },
}

impl<'cfg, 'tcx> MirExtractor<'cfg, 'tcx> {
    /// The callee `instance` under `typing_env`, whose node has the key `key`.
    pub(super) fn callee(
        &self,
        instance: Instance<'tcx>,
        typing_env: TypingEnv<'tcx>,
        key: InstanceKey,
    ) -> Callee<'tcx> {
        let def_id = instance.def_id();
        let def_path = self.names.def_path(def_id);
        let is_foreign = self.tcx.is_foreign_item(def_id);
        Callee {
            instance,
            typing_env,
            display: strip_global_alloc_suffix(key.name().to_owned()),
            key,
            extended: classify_extended_effects(&def_path, is_foreign),
            def_path,
            cache_key: canonical_def_key(self.tcx, def_id),
            attrs: self.tcx.codegen_fn_attrs(def_id),
            sysroot: SysrootCrate::of(self.tcx, def_id.krate),
            is_foreign,
        }
    }

    /// The rule that gives the effects of `callee` without a walk of its body, of the first that
    /// does: the user's trust overrides the models, a model overrides a summary of `summaries`,
    /// and the allocation-free functions come last.
    pub(super) fn bodyless(
        &self,
        callee: &Callee<'tcx>,
        summaries: Summaries,
    ) -> Option<Bodyless<'cfg>> {
        let link_symbol = callee.link_symbol();
        if self.assume.trusts_callee(&CalleeNames {
            def_path: &callee.def_path,
            cache_key: &callee.cache_key,
            display: &callee.display,
            link_symbol,
        }) {
            return Some(Bodyless::Free);
        }
        if self.may_have_model(callee) {
            let type_ctx = self.call_type_context(callee);
            if let Some(lookup) = self.models.lookup(&callee.def_path, link_symbol, &type_ctx) {
                return Some(Bodyless::Modeled(lookup, type_ctx));
            }
        }
        if let Some(summary) = self.cached_summary(callee, summaries) {
            return Some(Bodyless::Cached(summary));
        }
        let def_id = callee.instance.def_id();
        (matches!(self.tcx.def_kind(def_id), DefKind::Ctor(..))
            || is_known_pure_stdlib(
                self.tcx,
                def_id,
                &callee.def_path,
                Some(callee.instance.args),
            )
            || (callee.is_foreign && is_pure_foreign(self.tcx, callee)))
        .then_some(Bodyless::Free)
    }

    /// Whether a model or an allocator terminal of [`ModelRegistry::lookup`] may describe
    /// `callee`: a function of a sysroot crate, a foreign function, one with a link symbol, one of
    /// a dependency crate with models, or any function when the user names allocators. Elsewhere
    /// a path that happens to match a model is the user's own function, whose body the walk
    /// analyzes.
    ///
    /// [`ModelRegistry::lookup`]: heapguard_models::ModelRegistry::lookup
    fn may_have_model(&self, callee: &Callee<'tcx>) -> bool {
        let def_id = callee.instance.def_id();
        callee.sysroot.is_some()
            || callee.is_foreign
            || callee.link_symbol().is_some()
            || !self.models.custom_allocators.is_empty()
            || (!def_id.is_local()
                && has_dependency_models(self.tcx.crate_name(def_id.krate).as_str()))
    }

    /// The facts of the call of `callee` that the models read: the types of its arguments for a
    /// function of the standard library, and the in-place collect of a `collect` into a `Vec`.
    fn call_type_context(&self, callee: &Callee<'tcx>) -> CallTypeContext {
        if !callee.sysroot.is_some_and(SysrootCrate::is_stdlib) {
            return CallTypeContext::default();
        }
        let mut type_ctx = build_call_type_context(
            self.tcx,
            &self.names,
            callee.typing_env,
            callee.instance,
            &callee.def_path,
        );
        if is_vec_collect(self.tcx, callee.instance.def_id())
            && let Some(items) = self
                .in_place_items
                .get_or_init(|| InPlaceItems::find(self.tcx))
        {
            type_ctx.in_place_collect = items.facts(self.tcx, callee.typing_env, callee.instance);
        }
        type_ctx
    }

    /// The summary of `summaries` in the cache of the crate of `callee` that stands for it: by
    /// its cache key, its key or its path, or by its key alone for a generic function with MIR.
    fn cached_summary(
        &self,
        callee: &Callee<'tcx>,
        summaries: Summaries,
    ) -> Option<&'cfg CachedFunctionSummary> {
        let Summaries::Instance { specialized } = summaries else {
            return None;
        };
        let def_id = callee.instance.def_id();
        let cached = self.crate_summaries(def_id.krate)?;
        let mir_available = self.tcx.is_mir_available(def_id);
        if specialized && mir_available {
            return None;
        }
        let by_instance = cached.get(callee.key.key.as_str());
        if mir_available && callee.is_generic() {
            by_instance
        } else {
            cached
                .get(callee.cache_key.as_str())
                .or(by_instance)
                .or_else(|| cached.get(callee.def_path.as_str()))
        }
    }

    /// The node of `callee`, a local root when `is_local`, with the facts of its function.
    pub(super) fn insert_callee_node(&mut self, callee: Callee<'tcx>, is_local: bool) -> NodeId {
        let def_id = callee.instance.def_id();
        let span = to_source_span(self.tcx, self.tcx.def_span(def_id));
        let is_generic = callee.is_generic();
        // Calls into a `#[cold]` function are cold. Not those of the standard library: its cold
        // functions are the amortized growth of collections (`finish_grow`), which a hot path
        // pays; its panics are cold anyway, as diverging calls.
        let is_cold =
            callee.sysroot.is_none() && callee.attrs.flags.contains(CodegenFnAttrFlags::COLD);
        let node_id = self.graph.get_or_insert_node(
            callee.key.key,
            callee.display,
            callee.def_path,
            is_local,
        );
        let node = self.graph.node_mut(node_id);
        node.cache_key = callee.cache_key;
        node.span = span;
        node.is_generic = is_generic;
        node.is_polymorphic = callee.instance.args.has_non_region_param();
        node.local_extended = callee.extended;
        node.is_cold = is_cold;
        node_id
    }

    /// Gives the node `node_id` the effects of `rule`.
    pub(super) fn apply_bodyless(&mut self, node_id: NodeId, rule: Bodyless<'_>) {
        match rule {
            Bodyless::Free => {
                let node = self.graph.node_mut(node_id);
                node.is_model_derived = true;
                node.local_effects = EffectSummary::bottom();
            }
            Bodyless::Modeled(lookup, type_ctx) => {
                self.apply_model_lookup(node_id, lookup, &type_ctx);
            }
            Bodyless::Cached(summary) => {
                apply_cached_summary(self.graph.node_mut(node_id), summary);
            }
        }
    }
}

/// Whether the foreign function of `callee` uses no heap: a function of `alloc`, `blake3` or
/// `psm`, by its crate and name ([`is_pure_foreign_function`]), or a function of the C library,
/// by the symbol that its declaration of the C ABI (`extern "C"`, `extern "system"`) links to,
/// whichever crate declares it ([`is_pure_c_library_function`]). Two declarations of one symbol
/// link to one function, as `errno` declares `__errno_location` as `errno_location`; a
/// declaration of another ABI (`extern "Rust"`) is no function of the C library.
fn is_pure_foreign(tcx: TyCtxt<'_>, callee: &Callee<'_>) -> bool {
    let def_id = callee.instance.def_id();
    is_pure_foreign_function(
        tcx.crate_name(def_id.krate).as_str(),
        tcx.item_name(def_id).as_str(),
    ) || callee.link_symbol().is_some_and(|symbol| {
        is_pure_c_library_function(symbol, target_libc(tcx))
            && matches!(
                tcx.fn_sig(def_id).skip_binder().abi(),
                ExternAbi::C { .. } | ExternAbi::System { .. }
            )
    })
}

/// The C library of the target, which decides whether the functions of the C library that use no
/// heap are allocation-free ([`is_pure_c_library_function`]). It is [`TargetLibc::Other`] on
/// WebAssembly, where the symbol of a foreign function of an import module is not its name.
fn target_libc(tcx: TyCtxt<'_>) -> TargetLibc {
    let target = &tcx.sess.target;
    if target.os == Os::Linux && matches!(target.env, Env::Gnu | Env::Musl) {
        TargetLibc::GlibcOrMusl
    } else {
        TargetLibc::Other
    }
}
