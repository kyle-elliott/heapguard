//! The specs resolved for one crate analysis, lazily. A callee finds the specs that may describe it
//! by the name of its item, its link symbol, or the crate that defines it; each path of a spec
//! resolves on first need ([`PathResolver`]), and the facts of each callee item are kept.
//!
//! Precedence: a model or a purity comes from the most specific spec that matches, an exact one
//! (`Item`, `InherentMethod`, `ImplMethod`, `Foreign`, `LinkSymbol`) before `TypeMethods`, a
//! `Module` (the deepest first), `Named` and `Crate`. For purity a panic helper wins over any
//! other rule, and below the exact specs a scoped `BodyDecides` keeps a broader `Pure` off. The
//! extended effects of all the specs that match join.

use super::foreign::linked_c_function;
use super::guard::takes_callback;
use crate::identity::{PathResolver, Resolved};
use heapguard_models::{
    CFunction, ExtendedEffects, Model, ModelSpec, ModelTarget, NamePattern, Platform,
    PureCondition, TraitImpls, TyPattern, model_specs,
};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{CrateNum, DefId, LOCAL_CRATE};
use rustc_middle::ty::{self, GenericArgs, Instance, TraitRef, Ty, TyCtxt, TyKind, TypingEnv};
use rustc_span::{Symbol, sym};
use rustc_target::spec::{Env, Os};
use smallvec::SmallVec;
use std::cell::RefCell;

/// The index of a spec among the specs of the target ([`ModelIndex::specs`]).
type SpecId = u16;

/// How a spec's target matched a callee: the more specific level gives the model or the purity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    /// Every function of a crate.
    Crate,
    /// A function of a scope by its name.
    Named,
    /// A function of a module, `distance` parents below it.
    Module {
        /// The parents from the function up to the module.
        distance: u16,
    },
    /// A method of a type.
    TypeMethods,
    /// The item itself.
    Exact,
}

impl Level {
    /// The rank of the level: a higher rank is more specific.
    const fn rank(self) -> (u8, u16) {
        match self {
            Self::Crate => (0, 0),
            Self::Named => (1, 0),
            Self::Module { distance } => (2, u16::MAX - distance),
            Self::TypeMethods => (3, 0),
            Self::Exact => (4, 0),
        }
    }
}

/// A spec of a model or a purity that matched a callee item.
#[derive(Clone, Copy, Debug)]
struct Candidate {
    /// The spec.
    spec: SpecId,
    /// How it matched.
    level: Level,
    /// It matches only the instances whose self type (and trait arguments) its pattern names: a
    /// provided method of the trait, or the method of a blanket impl.
    by_self_ty: bool,
}

/// What the specs say about a callee item.
#[derive(Clone, Debug, Default)]
struct CalleeFacts {
    /// The specs of a model or a purity that match it.
    candidates: SmallVec<[Candidate; 2]>,
    /// The union of the extended effects of the specs that match it, with `PANIC` for a panic
    /// helper.
    extended: ExtendedEffects,
}

/// How a type fits a [`TyPattern`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fit {
    /// The type matches.
    Yes,
    /// The type holds a parameter where the pattern needs a type: an instance decides.
    Maybe,
    /// The type does not match.
    No,
}

impl Fit {
    /// Both fit: no if one does not, maybe if one may.
    const fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::No, _) | (_, Self::No) => Self::No,
            (Self::Maybe, _) | (_, Self::Maybe) => Self::Maybe,
            (Self::Yes, Self::Yes) => Self::Yes,
        }
    }

    /// Yes when `matches`, else no.
    const fn of(matches: bool) -> Self {
        if matches { Self::Yes } else { Self::No }
    }
}

/// The specs resolved for one crate analysis, lazily.
pub(crate) struct ModelIndex<'a, 'tcx> {
    tcx: TyCtxt<'tcx>,
    /// The resolution of the paths of the specs.
    resolver: &'a PathResolver<'a, 'tcx>,
    /// The specs of the target, in the order of [`model_specs`].
    specs: Vec<&'static ModelSpec>,
    /// The exact specs by the name of the item or method that they target (`push`, `next`).
    by_name: FxHashMap<Symbol, SmallVec<[SpecId; 2]>>,
    /// The `LinkSymbol` specs by their symbol.
    by_symbol: FxHashMap<Symbol, SmallVec<[SpecId; 1]>>,
    /// The scoped specs (`Module`, `TypeMethods`, `Named`, `Crate`) by the first segment of their
    /// path: the name of the crate that defines the functions they describe, or `std` for the
    /// functions of `core` and `alloc` that `std` re-exports ([`ModelIndex::each_match`]).
    scoped: FxHashMap<Symbol, SmallVec<[SpecId; 4]>>,
    /// The loaded crates whose functions a spec may describe: the sysroot crates and the crates
    /// that a spec names. A function of another crate has no spec unless it is foreign or has a
    /// link symbol.
    spec_crates: FxHashSet<CrateNum>,
    /// The facts of each callee item, on first query.
    facts: RefCell<FxHashMap<DefId, CalleeFacts>>,
    /// The signature guard of each item that a purity rule describes ([`takes_callback`]).
    takes_callback: RefCell<FxHashMap<DefId, bool>>,
    /// Whether a crate declares a foreign function of a symbol, for the entries of the C
    /// libraries that require one ([`CFunction::requires_declared`]), on first query.
    declares: RefCell<FxHashMap<(CrateNum, Symbol), bool>>,
}

impl<'a, 'tcx> ModelIndex<'a, 'tcx> {
    /// The specs of the target of `tcx`, indexed by name, symbol and crate; nothing resolves yet.
    pub(crate) fn new(tcx: TyCtxt<'tcx>, resolver: &'a PathResolver<'a, 'tcx>) -> Self {
        let specs: Vec<&'static ModelSpec> = model_specs()
            .filter(|spec| holds_on_target(tcx, spec.platform))
            .collect();
        let mut by_name: FxHashMap<Symbol, SmallVec<[SpecId; 2]>> = FxHashMap::default();
        let mut by_symbol: FxHashMap<Symbol, SmallVec<[SpecId; 1]>> = FxHashMap::default();
        let mut scoped: FxHashMap<Symbol, SmallVec<[SpecId; 4]>> = FxHashMap::default();
        let mut crate_names: FxHashSet<Symbol> = [sym::core, sym::alloc, sym::std, sym::proc_macro]
            .into_iter()
            .collect();
        for (idx, spec) in specs.iter().enumerate() {
            let id = SpecId::try_from(idx).expect("fewer specs than `u16::MAX`");
            let first = |path: &str| Symbol::intern(path.split("::").next().unwrap_or(path));
            let last = |path: &str| Symbol::intern(path.rsplit("::").next().unwrap_or(path));
            match spec.target {
                ModelTarget::Item(path) => {
                    crate_names.insert(first(path));
                    by_name.entry(last(path)).or_default().push(id);
                }
                ModelTarget::ImplMethod { trait_, method, .. } => {
                    crate_names.insert(first(trait_));
                    by_name.entry(Symbol::intern(method)).or_default().push(id);
                }
                ModelTarget::InherentMethod { method, .. } => {
                    by_name.entry(Symbol::intern(method)).or_default().push(id);
                }
                ModelTarget::Foreign { krate, name } => {
                    crate_names.insert(Symbol::intern(krate));
                    by_name.entry(Symbol::intern(name)).or_default().push(id);
                }
                ModelTarget::LinkSymbol(symbol) => {
                    by_symbol
                        .entry(Symbol::intern(symbol))
                        .or_default()
                        .push(id);
                }
                ModelTarget::Module { path, .. }
                | ModelTarget::Named { scope: path, .. }
                | ModelTarget::Crate(path)
                | ModelTarget::TypeMethods {
                    self_ty: TyPattern::Adt(path),
                    ..
                } => {
                    let krate = first(path);
                    crate_names.insert(krate);
                    scoped.entry(krate).or_default().push(id);
                }
                ModelTarget::TypeMethods { .. } => {}
            }
        }
        let spec_crates = tcx
            .crates(())
            .iter()
            .copied()
            .chain(resolver.names_local_crate().then_some(LOCAL_CRATE))
            .filter(|&krate| crate_names.contains(&tcx.crate_name(krate)))
            .collect();
        Self {
            tcx,
            resolver,
            specs,
            by_name,
            by_symbol,
            scoped,
            spec_crates,
            facts: RefCell::default(),
            takes_callback: RefCell::default(),
            declares: RefCell::default(),
        }
    }

    /// The specs of the target.
    pub(crate) fn specs(&self) -> &[&'static ModelSpec] {
        &self.specs
    }

    /// The model of the call of `instance`, of the most specific spec of a model (an allocator
    /// terminal, a semantic model, or no edge) that matches it.
    pub(crate) fn model(&self, instance: Instance<'tcx>) -> Option<Model> {
        self.with_facts(instance.def_id(), |facts| {
            self.most_specific(facts, instance, |model| {
                matches!(
                    model,
                    Model::Terminal { .. } | Model::Semantic(_) | Model::Omitted
                )
            })
            .map(|spec| spec.model)
        })
    }

    /// Whether the call of `instance` never uses the heap: a spec of a purity whose condition
    /// holds on it, unless a type argument of the instance is callable or the signature of its
    /// function takes a callback ([`takes_callback`]), whose code the rule does not see.
    pub(crate) fn is_pure(&self, instance: Instance<'tcx>) -> bool {
        // A higher-order combinator instantiated with a closure, a function item, a coroutine or
        // a function pointer runs that code (`opt.map(|x| Box::new(x))`), whatever its path.
        if instance.args.types().any(is_callable) {
            return false;
        }
        let def_id = instance.def_id();
        let Some(purity) = self.with_facts(def_id, |facts| self.purity(facts, instance)) else {
            return false;
        };
        let holds = match purity {
            Model::Panic => true,
            Model::Pure(condition) => self.condition_holds(condition, instance.args),
            _ => false,
        };
        holds && !self.takes_callback(def_id)
    }

    /// The extended effects of a call of `def_id`: atomics, locks, blocking, panics, I/O.
    pub(crate) fn extended(&self, def_id: DefId) -> ExtendedEffects {
        self.with_facts(def_id, |facts| facts.extended)
    }

    /// Whether a spec of a purity (pure, a panic helper, or decided by the body) matches the item
    /// `def_id`, whatever its instance.
    pub(super) fn has_purity_rule(&self, def_id: DefId) -> bool {
        self.with_facts(def_id, |facts| {
            facts.candidates.iter().any(|candidate| {
                matches!(
                    self.specs[usize::from(candidate.spec)].model,
                    Model::Pure(_) | Model::Panic
                )
            })
        })
    }

    /// The function of a C library that the foreign item `def_id` links to
    /// ([`linked_c_function`]), when its entry applies: the crate that declares `def_id` also
    /// declares the symbol that the entry requires, if any (`pyo3-ffi` declares
    /// `PyErr_GetRaisedException` only for Python 3.12 and later).
    pub(crate) fn c_library_function(&self, def_id: DefId) -> Option<&'static CFunction> {
        let function = linked_c_function(self.tcx, def_id)?;
        function
            .requires_declared
            .is_none_or(|symbol| self.declares(def_id.krate, Symbol::intern(symbol)))
            .then_some(function)
    }

    /// Whether the crate `krate` declares a foreign function that links to `symbol`, memoized.
    fn declares(&self, krate: CrateNum, symbol: Symbol) -> bool {
        if let Some(&declares) = self.declares.borrow().get(&(krate, symbol)) {
            return declares;
        }
        let tcx = self.tcx;
        let declares = tcx
            .foreign_modules(krate)
            .values()
            .flat_map(|module| module.foreign_items.iter().copied())
            .any(|item| {
                tcx.def_kind(item) == DefKind::Fn
                    && tcx.codegen_fn_attrs(item).symbol_name == Some(symbol)
            });
        self.declares.borrow_mut().insert((krate, symbol), declares);
        declares
    }

    /// Whether the signature of `def_id` takes a callback, memoized.
    pub(crate) fn takes_callback(&self, def_id: DefId) -> bool {
        if let Some(&takes) = self.takes_callback.borrow().get(&def_id) {
            return takes;
        }
        let takes = takes_callback(self.tcx, def_id);
        self.takes_callback.borrow_mut().insert(def_id, takes);
        takes
    }

    /// Whether `path` names `def_id`: one of its items, or a child of one of its parents by the
    /// name of `def_id`.
    pub(crate) fn names(&self, path: &'static str, def_id: DefId) -> bool {
        self.is_resolved(&self.resolver.resolve(path), def_id)
    }

    /// Whether `def_id` is an item of `resolved`.
    fn is_resolved(&self, resolved: &Resolved, def_id: DefId) -> bool {
        match resolved {
            Resolved::Items(items) => items.contains(&def_id),
            Resolved::Child { parents, name } => {
                self.tcx.opt_item_name(def_id) == Some(*name)
                    && self
                        .tcx
                        .opt_parent(def_id)
                        .is_some_and(|parent| parents.contains(&parent))
            }
            Resolved::Nothing => false,
        }
    }

    /// `f` of the facts of `def_id`, computed on first query.
    fn with_facts<R>(&self, def_id: DefId, f: impl FnOnce(&CalleeFacts) -> R) -> R {
        if let Some(facts) = self.facts.borrow().get(&def_id) {
            return f(facts);
        }
        let facts = self.compute_facts(def_id);
        let out = f(&facts);
        self.facts.borrow_mut().insert(def_id, facts);
        out
    }

    /// The specs that match the item `def_id`.
    fn compute_facts(&self, def_id: DefId) -> CalleeFacts {
        let mut facts = CalleeFacts::default();
        self.each_match(def_id, |id, level, by_self_ty| {
            self.add(&mut facts, id, level, by_self_ty);
        });
        facts
    }

    /// Calls `f` with each spec that matches the item `def_id`, its level, and whether only the
    /// instances whose self type its pattern names match.
    fn each_match(&self, def_id: DefId, mut f: impl FnMut(SpecId, Level, bool)) {
        let tcx = self.tcx;
        let in_spec_crate = self.spec_crates.contains(&def_id.krate);
        let foreign = tcx.is_foreign_item(def_id);
        let symbol = if self.by_symbol.is_empty() {
            None
        } else {
            tcx.codegen_fn_attrs(def_id).symbol_name
        };
        // A function of a crate without specs (the user's) has none.
        if !in_spec_crate && !foreign && symbol.is_none() {
            return;
        }
        if let Some(bucket) = tcx.opt_item_name(def_id).and_then(|n| self.by_name.get(&n)) {
            for &id in bucket {
                if let Some(by_self_ty) = self.matches_exact(self.specs[usize::from(id)], def_id) {
                    f(id, Level::Exact, by_self_ty);
                }
            }
        }
        if let Some(bucket) = symbol.and_then(|symbol| self.by_symbol.get(&symbol)) {
            for &id in bucket {
                f(id, Level::Exact, false);
            }
        }
        if !in_spec_crate {
            return;
        }
        let krate = tcx.crate_name(def_id.krate);
        // A scope spelled in `std` (`std::io::BufWriter::flush_buf`) names the items that `std`
        // re-exports from `core` and `alloc`, which define them.
        let facade = matches!(krate, sym::core | sym::alloc).then_some(sym::std);
        for key in std::iter::once(krate).chain(facade) {
            for &id in self.scoped.get(&key).into_iter().flatten() {
                if let Some(level) = self.matches_scoped(self.specs[usize::from(id)], def_id) {
                    f(id, level, false);
                }
            }
        }
    }

    /// Whether the spec at `index` of [`ModelIndex::specs`] matches the item `def_id`.
    pub(crate) fn describes(&self, index: usize, def_id: DefId) -> bool {
        let mut found = false;
        self.each_match(def_id, |id, _, _| found |= usize::from(id) == index);
        found
    }

    /// Adds the spec `id` that matched at `level` to `facts`: its extended effects join, a model
    /// or a purity becomes a candidate.
    fn add(&self, facts: &mut CalleeFacts, id: SpecId, level: Level, by_self_ty: bool) {
        match self.specs[usize::from(id)].model {
            // The extended effects belong to the item, whatever the instance.
            Model::Extended(effects) => {
                if !by_self_ty {
                    facts.extended |= effects;
                }
            }
            model => {
                if model == Model::Panic {
                    facts.extended |= ExtendedEffects::PANIC;
                }
                facts.candidates.push(Candidate {
                    spec: id,
                    level,
                    by_self_ty,
                });
            }
        }
    }

    /// Whether the exact `spec` matches the item `def_id`: `Some(true)` when only the instances
    /// whose self type its pattern names do.
    fn matches_exact(&self, spec: &ModelSpec, def_id: DefId) -> Option<bool> {
        let tcx = self.tcx;
        match spec.target {
            ModelTarget::Item(path) => self.names(path, def_id).then_some(false),
            ModelTarget::InherentMethod { self_ty, .. } => {
                let impl_id = tcx.inherent_impl_of_assoc(def_id)?;
                let fit = self.fit(
                    self_ty,
                    tcx.type_of(impl_id)
                        .instantiate_identity()
                        .skip_normalization(),
                );
                (fit != Fit::No).then_some(false)
            }
            ModelTarget::ImplMethod {
                trait_,
                self_ty,
                trait_args,
                ..
            } => {
                if let Some(impl_id) = tcx.trait_impl_of_assoc(def_id) {
                    let trait_ref = tcx
                        .impl_trait_ref(impl_id)
                        .instantiate_identity()
                        .skip_normalization();
                    if !self.names(trait_, trait_ref.def_id) {
                        return None;
                    }
                    // A blanket impl (`impl<T: Display> ToString for T`, `impl<T> From<T> for T`)
                    // stands for the types without an impl of their own: a pattern of an ADT
                    // names the impls of that ADT, not the blanket one.
                    if matches!(trait_ref.self_ty().kind(), TyKind::Param(_))
                        && matches!(self_ty, TyPattern::Adt(_) | TyPattern::AdtOf(..))
                    {
                        return None;
                    }
                    match self.fit_trait_ref(self_ty, trait_args, trait_ref) {
                        Fit::Yes => Some(false),
                        Fit::Maybe => Some(true),
                        Fit::No => None,
                    }
                } else {
                    let trait_id = tcx.trait_of_assoc(def_id)?;
                    self.names(trait_, trait_id)
                        .then_some(!matches!(self_ty, TyPattern::Any) || !trait_args.is_empty())
                }
            }
            ModelTarget::Foreign { krate, .. } => (tcx.is_foreign_item(def_id)
                && tcx.crate_name(def_id.krate).as_str() == krate)
                .then_some(false),
            ModelTarget::LinkSymbol(_)
            | ModelTarget::Module { .. }
            | ModelTarget::TypeMethods { .. }
            | ModelTarget::Named { .. }
            | ModelTarget::Crate(_) => None,
        }
    }

    /// The level at which the scoped `spec` matches the item `def_id`, a function of a crate of
    /// the name that `spec` names.
    fn matches_scoped(&self, spec: &ModelSpec, def_id: DefId) -> Option<Level> {
        let tcx = self.tcx;
        match spec.target {
            ModelTarget::Crate(name) => {
                (tcx.crate_name(def_id.krate).as_str() == name).then_some(Level::Crate)
            }
            ModelTarget::Module {
                path,
                except,
                trait_impls,
            } => {
                let distance = self.distance_below(def_id, path)?;
                let excepted = except.iter().any(|&item| self.names(item, def_id))
                    || !self.covers_trait_impl(trait_impls, def_id);
                (!excepted).then_some(Level::Module { distance })
            }
            ModelTarget::Named { scope, name } => {
                let named = name_fits(name, tcx.opt_item_name(def_id)?.as_str());
                (named && self.distance_below(def_id, scope).is_some()).then_some(Level::Named)
            }
            ModelTarget::TypeMethods {
                self_ty,
                trait_impls,
            } => {
                let impl_id = tcx.impl_of_assoc(def_id)?;
                let self_ty_of_impl = tcx
                    .type_of(impl_id)
                    .instantiate_identity()
                    .skip_normalization();
                (self.fit(self_ty, self_ty_of_impl) == Fit::Yes
                    && self.covers_trait_impl(trait_impls, def_id))
                .then_some(Level::TypeMethods)
            }
            ModelTarget::Item(_)
            | ModelTarget::InherentMethod { .. }
            | ModelTarget::ImplMethod { .. }
            | ModelTarget::Foreign { .. }
            | ModelTarget::LinkSymbol(_) => None,
        }
    }

    /// Whether a scoped spec whose trait impls are `trait_impls` covers `def_id`: a function or
    /// inherent method, or a method of a trait impl that `trait_impls` covers (or an item that
    /// one defines, a closure).
    fn covers_trait_impl(&self, trait_impls: TraitImpls, def_id: DefId) -> bool {
        if trait_impls == TraitImpls::All {
            return true;
        }
        let Some(impl_id) = enclosing_trait_impl(self.tcx, def_id) else {
            return true;
        };
        match trait_impls {
            TraitImpls::All => true,
            TraitImpls::Excluded => false,
            TraitImpls::Only(traits) => {
                let trait_id = self
                    .tcx
                    .impl_trait_ref(impl_id)
                    .instantiate_identity()
                    .skip_normalization()
                    .def_id;
                traits.iter().any(|&path| self.names(path, trait_id))
            }
        }
    }

    /// The parents from `def_id` up to the first item that `path` names (a module or a crate
    /// root), if one is an ancestor.
    fn distance_below(&self, def_id: DefId, path: &'static str) -> Option<u16> {
        let scopes = self.resolver.resolve(path);
        if matches!(scopes, Resolved::Nothing) {
            return None;
        }
        let mut distance = 0u16;
        let mut current = def_id;
        while let Some(parent) = self.tcx.opt_parent(current) {
            distance = distance.saturating_add(1);
            if self.is_resolved(&scopes, parent) {
                return Some(distance);
            }
            current = parent;
        }
        None
    }

    /// The most specific candidate of `facts` whose model `keep` keeps and that matches
    /// `instance`.
    fn most_specific(
        &self,
        facts: &CalleeFacts,
        instance: Instance<'tcx>,
        keep: impl Fn(Model) -> bool,
    ) -> Option<&'static ModelSpec> {
        facts
            .candidates
            .iter()
            .filter(|candidate| {
                let spec = self.specs[usize::from(candidate.spec)];
                keep(spec.model) && (!candidate.by_self_ty || self.instance_fits(spec, instance))
            })
            .max_by_key(|candidate| candidate.level.rank())
            .map(|candidate| self.specs[usize::from(candidate.spec)])
    }

    /// The purity of `instance` from the candidates of `facts`: a panic helper; else the most
    /// specific exact spec of a purity; else a scoped `BodyDecides`; else the most specific scoped
    /// `Pure`.
    fn purity(&self, facts: &CalleeFacts, instance: Instance<'tcx>) -> Option<Model> {
        let is_purity = |model| matches!(model, Model::Pure(_) | Model::BodyDecides | Model::Panic);
        let matching = || {
            facts.candidates.iter().filter(move |candidate| {
                let spec = self.specs[usize::from(candidate.spec)];
                is_purity(spec.model)
                    && (!candidate.by_self_ty || self.instance_fits(spec, instance))
            })
        };
        let model = |candidate: &Candidate| self.specs[usize::from(candidate.spec)].model;
        if matching().any(|candidate| model(candidate) == Model::Panic) {
            return Some(Model::Panic);
        }
        if let Some(exact) = matching()
            .filter(|candidate| candidate.level == Level::Exact)
            .max_by_key(|candidate| model(candidate) == Model::BodyDecides)
        {
            return Some(model(exact));
        }
        if matching().any(|candidate| model(candidate) == Model::BodyDecides) {
            return Some(Model::BodyDecides);
        }
        matching()
            .max_by_key(|candidate| candidate.level.rank())
            .map(model)
    }

    /// Whether the self type and the trait arguments of `instance`, a method of an impl or a
    /// trait, fit the pattern of the `ImplMethod` `spec`.
    fn instance_fits(&self, spec: &ModelSpec, instance: Instance<'tcx>) -> bool {
        let ModelTarget::ImplMethod {
            self_ty,
            trait_args,
            ..
        } = spec.target
        else {
            return true;
        };
        let tcx = self.tcx;
        let def_id = instance.def_id();
        let trait_ref = if let Some(impl_id) = tcx.trait_impl_of_assoc(def_id) {
            let impl_args = instance.args.truncate_to(tcx, tcx.generics_of(impl_id));
            tcx.impl_trait_ref(impl_id)
                .instantiate(tcx, impl_args)
                .skip_normalization()
        } else if let Some(trait_id) = tcx.trait_of_assoc(def_id) {
            let trait_args = instance.args.truncate_to(tcx, tcx.generics_of(trait_id));
            TraitRef::new_from_args(tcx, trait_id, trait_args)
        } else {
            return false;
        };
        self.fit_trait_ref(self_ty, trait_args, trait_ref) == Fit::Yes
    }

    /// How `trait_ref` fits the self type `self_ty` and the trait arguments `trait_args` (empty
    /// for any).
    pub(super) fn fit_trait_ref(
        &self,
        self_ty: TyPattern,
        trait_args: &[TyPattern],
        trait_ref: TraitRef<'tcx>,
    ) -> Fit {
        let mut fit = self.fit(self_ty, trait_ref.self_ty());
        for (idx, &pattern) in trait_args.iter().enumerate() {
            let Some(arg) = trait_ref
                .args
                .get(idx + 1)
                .and_then(ty::GenericArg::as_type)
            else {
                return Fit::No;
            };
            fit = fit.and(self.fit(pattern, arg));
        }
        fit
    }

    /// How `ty` fits `pattern`.
    fn fit(&self, pattern: TyPattern, ty: Ty<'tcx>) -> Fit {
        match (pattern, ty.kind()) {
            (TyPattern::Any, _)
            | (TyPattern::Str, TyKind::Str)
            | (TyPattern::Param, TyKind::Param(_)) => Fit::Yes,
            (TyPattern::Param, _) => Fit::No,
            (
                _,
                TyKind::Param(_)
                | TyKind::Alias(..)
                | TyKind::Bound(..)
                | TyKind::Placeholder(_)
                | TyKind::Infer(_),
            ) => Fit::Maybe,
            (TyPattern::Adt(path), TyKind::Adt(adt, _)) => Fit::of(self.names(path, adt.did())),
            (TyPattern::AdtOf(path, inner), TyKind::Adt(adt, args)) => {
                if !self.names(path, adt.did()) {
                    return Fit::No;
                }
                args.types()
                    .next()
                    .map_or(Fit::No, |first| self.fit(*inner, first))
            }
            (TyPattern::Ref(inner), TyKind::Ref(_, referent, ty::Mutability::Not)) => {
                self.fit(*inner, *referent)
            }
            (TyPattern::Dyn(path), TyKind::Dynamic(predicates, ..)) => Fit::of(
                predicates
                    .principal_def_id()
                    .is_some_and(|principal| self.names(path, principal)),
            ),
            (TyPattern::Slice(inner), TyKind::Slice(elem))
            | (TyPattern::Array(inner), TyKind::Array(elem, _)) => self.fit(*inner, *elem),
            (
                TyPattern::Prim(name),
                TyKind::Bool | TyKind::Char | TyKind::Int(_) | TyKind::Uint(_) | TyKind::Float(_),
            ) => Fit::of(ty.to_string() == name),
            _ => Fit::No,
        }
    }

    /// Whether `condition` holds on the call with the arguments `args`.
    fn condition_holds(&self, condition: PureCondition, args: GenericArgs<'tcx>) -> bool {
        let tcx = self.tcx;
        match condition {
            PureCondition::Always => true,
            PureCondition::CoreTypeArgs => args.types().all(|ty| is_pure_core_type(tcx, ty, 0)),
            PureCondition::FirstArgNoDrop => args.types().next().is_some_and(|ty| {
                is_concrete(ty) && !ty.needs_drop(tcx, TypingEnv::fully_monomorphized())
            }),
            PureCondition::LinuxGnu => {
                let target = &tcx.sess.target;
                target.os == Os::Linux && target.env != Env::Musl
            }
            PureCondition::FirstArgAdt(path) => args.types().next().is_some_and(
                |ty| matches!(ty.kind(), TyKind::Adt(adt, _) if self.names(path, adt.did())),
            ),
        }
    }
}

/// Whether the name `name` fits `pattern`.
pub(super) fn name_fits(pattern: NamePattern, name: &str) -> bool {
    match pattern {
        NamePattern::Exact(exact) => name == exact,
        NamePattern::Prefix(prefix) => name.starts_with(prefix),
        NamePattern::NotPrefix(prefix) => !name.starts_with(prefix),
    }
}

/// Whether the items of a spec of `platform` exist on the target of `tcx`.
fn holds_on_target(tcx: TyCtxt<'_>, platform: Platform) -> bool {
    let target = &tcx.sess.target;
    match platform {
        Platform::Any => true,
        Platform::Unix => target.families.iter().any(|family| family == "unix"),
        Platform::Linux => target.os == Os::Linux,
        Platform::Windows => target.os == Os::Windows,
        Platform::Wasm => target.is_like_wasm,
        Platform::NotWasm => !target.is_like_wasm,
        Platform::CLibrary => !(target.is_like_wasm && matches!(target.os, Os::Unknown | Os::None)),
    }
}

/// Whether `ty`, behind references, is a closure, a coroutine, a function item or a function
/// pointer.
fn is_callable(ty: Ty<'_>) -> bool {
    matches!(
        ty.peel_refs().kind(),
        TyKind::Closure(..)
            | TyKind::Coroutine(..)
            | TyKind::CoroutineClosure(..)
            | TyKind::FnDef(..)
            | TyKind::FnPtr(..)
    )
}

/// Whether `ty` has no parameter, inference variable or alias, so `needs_drop` holds for it.
fn is_concrete(ty: Ty<'_>) -> bool {
    use ty::TypeVisitableExt;
    crate::rustc_util::is_concrete_monomorphic(ty) && !ty.has_opaque_types() && !ty.has_aliases()
}

/// The depth to which [`is_pure_core_type`] walks a type, in nested types: deeper types are too
/// unusual to pay the walk for.
const MAX_CORE_TYPE_DEPTH: usize = 6;

/// The trait impl that defines `def_id`, a method of the impl or an item that one defines (a
/// closure).
fn enclosing_trait_impl(tcx: TyCtxt<'_>, def_id: DefId) -> Option<DefId> {
    let mut current = def_id;
    while let Some(parent) = tcx.opt_parent(current) {
        if matches!(tcx.def_kind(parent), DefKind::Impl { of_trait: true }) {
            return Some(parent);
        }
        current = parent;
    }
    None
}

/// The modules of `core` whose types run code that their type does not show: an allocator
/// (`alloc`), a formatter over a writer (`fmt`), a waker (`task`); or whose trait impls have
/// extended effects, which a generic function of `core` that forwards to them shows only when
/// the walk enters it: the borrow of a `RefCell` panics (`cell`, `PartialEq`, `Clone`), so does an
/// overflowing `Duration` (`time`, `Sum`, `Add`), and an atomic loads (`sync`, `Debug`).
const IMPURE_CORE_MODULES: [&str; 6] = ["alloc", "fmt", "task", "cell", "time", "sync"];

/// Whether `ty` is built solely from primitive types and pure `core` types, so any `core` trait
/// implementation on it lives in `core` and cannot allocate. A type of `core` is pure unless a
/// module of [`IMPURE_CORE_MODULES`] defines it.
pub(crate) fn is_pure_core_type(tcx: TyCtxt<'_>, ty: Ty<'_>, depth: usize) -> bool {
    if depth > MAX_CORE_TYPE_DEPTH {
        return false;
    }
    match ty.kind() {
        TyKind::Bool
        | TyKind::Char
        | TyKind::Int(_)
        | TyKind::Uint(_)
        | TyKind::Float(_)
        | TyKind::Str
        | TyKind::Never => true,
        TyKind::Ref(_, inner, _)
        | TyKind::RawPtr(inner, _)
        | TyKind::Slice(inner)
        | TyKind::Array(inner, _) => is_pure_core_type(tcx, *inner, depth + 1),
        TyKind::Tuple(elems) => elems.iter().all(|t| is_pure_core_type(tcx, t, depth + 1)),
        TyKind::Adt(adt, args) => {
            tcx.crate_name(adt.did().krate) == sym::core
                && !in_impure_core_module(tcx, adt.did())
                && args.types().all(|t| is_pure_core_type(tcx, t, depth + 1))
        }
        _ => false,
    }
}

/// Whether a top-level module of `core` of [`IMPURE_CORE_MODULES`] defines `def_id`.
fn in_impure_core_module(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    let mut current = def_id;
    while let Some(parent) = tcx.opt_parent(current) {
        if parent.is_crate_root() {
            return tcx
                .opt_item_name(current)
                .is_some_and(|name| IMPURE_CORE_MODULES.contains(&name.as_str()));
        }
        current = parent;
    }
    false
}
