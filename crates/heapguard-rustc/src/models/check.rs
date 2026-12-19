//! The self-checks of the models that `cargo heapguard doctor` runs on the crates that a generated
//! crate loads: every spec resolves to items (a toolchain move leaves none dead), no two specs of
//! one kind describe one item, no exact pure spec describes a function that takes a callback, and
//! the signature guard refuses each function that a purity rule covers and whose signature takes a
//! callback, and the data of the C libraries agrees with the specs and with the crates that bind
//! them.

use super::foreign::target_libc;
use super::index::{Fit, ModelIndex, name_fits};
use crate::identity::{CrateNames, PathResolver, Resolved, primitive};
use heapguard_models::{
    CEffect, Model, ModelSpec, ModelTarget, NamePattern, PureCondition, TraitImpls, TyPattern,
    c_libraries, c_library_functions,
};
use heapguard_report::SelfCheck;
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{CrateNum, DefId, DefIndex};
use rustc_metadata::creader::CStore;
use rustc_middle::ty::fast_reject::SimplifiedType;
use rustc_middle::ty::{GenericArgs, Instance, TyCtxt};
use rustc_span::Symbol;
use smallvec::SmallVec;
use std::cell::RefCell;

/// The definitions of one crate, each with its parent and name.
type CrateDefinitions = Vec<(DefId, Option<DefId>, Option<Symbol>)>;

/// The definitions of the loaded crates, scanned once per crate that a check needs.
struct Definitions<'tcx> {
    tcx: TyCtxt<'tcx>,
    /// The definitions of each scanned crate.
    crates: RefCell<FxHashMap<CrateNum, CrateDefinitions>>,
}

impl<'tcx> Definitions<'tcx> {
    /// No crate scanned yet.
    fn new(tcx: TyCtxt<'tcx>) -> Self {
        Self {
            tcx,
            crates: RefCell::default(),
        }
    }

    /// `f` of each definition of `krate`, with its parent and name.
    fn each(&self, krate: CrateNum, mut f: impl FnMut(DefId, Option<DefId>, Option<Symbol>)) {
        let tcx = self.tcx;
        let mut crates = self.crates.borrow_mut();
        let defs = crates.entry(krate).or_insert_with(|| {
            let count = CStore::from_tcx(tcx).num_def_ids_untracked(krate);
            (0..count)
                .map(|index| {
                    let def_id = DefId {
                        krate,
                        index: DefIndex::from_usize(index),
                    };
                    (def_id, tcx.opt_parent(def_id), tcx.opt_item_name(def_id))
                })
                .collect()
        });
        for &(def_id, parent, name) in defs.iter() {
            f(def_id, parent, name);
        }
    }

    /// The definitions named `name` whose parent is one of `parents`: the items that the metadata
    /// of their crate does not list ([`Resolved::Child`]).
    fn children(&self, parents: &[DefId], name: Symbol) -> SmallVec<[DefId; 2]> {
        let mut out = SmallVec::new();
        let crates: FxHashSet<CrateNum> = parents.iter().map(|parent| parent.krate).collect();
        for krate in crates {
            self.each(krate, |def_id, parent, def_name| {
                if def_name == Some(name) && parent.is_some_and(|p| parents.contains(&p)) {
                    out.push(def_id);
                }
            });
        }
        out
    }
}

/// The self-check of the specs of the target of `tcx`: each spec of a loaded crate
/// ([`Checker::is_checked`]) resolves to items unless it is optional, no two specs of one kind of result describe one item, and no exact pure spec
/// describes a function whose signature takes a callback.
pub(crate) fn check_specs(tcx: TyCtxt<'_>) -> SelfCheck {
    let crates = CrateNames::new(tcx);
    let resolver = PathResolver::new(tcx, &crates, false);
    let index = ModelIndex::new(tcx, &resolver);
    let definitions = Definitions::new(tcx);
    let resolution = Checker {
        tcx,
        resolver: &resolver,
        index: &index,
        definitions: &definitions,
    };
    let mut problems = Vec::new();
    let mut checked = 0;
    let mut described: FxHashMap<(u8, DefId), &'static ModelSpec> = FxHashMap::default();
    for (at, &spec) in index.specs().iter().enumerate() {
        if !resolution.is_checked(spec.target) {
            continue;
        }
        let items = match resolution.items(at, spec) {
            Ok(items) => items,
            Err(_) if spec.optional => continue,
            Err(why) => {
                checked += 1;
                problems.push(format!("the spec of {:?} {why}", spec.target));
                continue;
            }
        };
        checked += 1;
        for item in items {
            // A path also names the module of its name (`std::thread::current`).
            if matches!(tcx.def_kind(item), DefKind::Fn | DefKind::AssocFn)
                && !index.describes(at, item)
            {
                problems.push(format!(
                    "the spec of {:?} names `{}`, which the index does not match to it",
                    spec.target,
                    tcx.def_path_str(item)
                ));
            }
            if let Some(other) = described.insert((kind(spec.model), item), spec)
                && !std::ptr::eq(other, spec)
            {
                problems.push(format!(
                    "the specs of {:?} and {:?} describe the item `{}`",
                    other.target,
                    spec.target,
                    tcx.def_path_str(item)
                ));
            }
            if matches!(spec.model, Model::Pure(_)) && index.takes_callback(item) {
                problems.push(format!(
                    "the pure spec of {:?} describes `{}`, whose signature takes a callback",
                    spec.target,
                    tcx.def_path_str(item)
                ));
            }
        }
    }
    SelfCheck {
        name: "model specs".to_owned(),
        checked,
        problems,
    }
}

/// The self-check of the signature guard: each function of `core`, `alloc` and `std` that a
/// purity rule covers and whose signature takes a callback is not pure. `checked` counts those
/// functions.
pub(crate) fn check_signature_guard(tcx: TyCtxt<'_>) -> SelfCheck {
    let crates = CrateNames::new(tcx);
    let resolver = PathResolver::new(tcx, &crates, false);
    let index = ModelIndex::new(tcx, &resolver);
    let definitions = Definitions::new(tcx);
    let mut checked = 0;
    let mut problems = Vec::new();
    for &krate in tcx.crates(()) {
        if !matches!(tcx.crate_name(krate).as_str(), "core" | "alloc" | "std") {
            continue;
        }
        definitions.each(krate, |def_id, _, _| {
            if !matches!(tcx.def_kind(def_id), DefKind::Fn | DefKind::AssocFn)
                || !index.has_purity_rule(def_id)
                || !index.takes_callback(def_id)
            {
                return;
            }
            checked += 1;
            let instance = Instance::new_raw(def_id, GenericArgs::identity_for_item(tcx, def_id));
            if index.is_pure(instance) {
                problems.push(format!(
                    "`{}` takes a callback but is pure",
                    tcx.def_path_str(def_id)
                ));
            }
        });
    }
    SelfCheck {
        name: "signature guard".to_owned(),
        checked,
        problems,
    }
}

/// The self-check of the data of the C libraries on the target of `tcx`
/// ([`c_library_functions`]): no exact spec names a function of the data (a `LinkSymbol` spec of
/// its symbol, a `Foreign` spec of a crate of its library by its name), which would describe it
/// twice; no spec that matches a declaration of a loaded crate that links to a function of the
/// data contradicts it, as the spec wins (a model, or a purity of a function that uses the heap or
/// a foreign allocator; the purity of the module `std::sys::io::error` agrees with the declaration
/// of `__errno_location` in it); and the data of a library whose crate the toolchain loads
/// (`libc`, which `std` depends on) matches a declaration of that crate, so a toolchain whose
/// crate links its functions to other symbols does not leave the data dead. A declaration links
/// to a function of the data as the analysis sees it ([`ModelIndex::c_library_function`]): an
/// entry that requires another symbol of its crate (`requires-declared`) counts only where that
/// crate declares it. `checked` counts the functions of the data on the target and the
/// declarations of the loaded crates that link to one.
pub(crate) fn check_c_library_data(tcx: TyCtxt<'_>) -> SelfCheck {
    let crates = CrateNames::new(tcx);
    let resolver = PathResolver::new(tcx, &crates, false);
    let index = ModelIndex::new(tcx, &resolver);
    let libc = target_libc(tcx);
    let mut checked = 0;
    let mut problems = Vec::new();
    for function in c_library_functions()
        .iter()
        .filter(|function| function.library.holds_on(libc))
    {
        checked += 1;
        for spec in index.specs() {
            let names = match spec.target {
                ModelTarget::LinkSymbol(symbol) => symbol == function.symbol,
                ModelTarget::Foreign { krate, name } => {
                    name == function.symbol && function.library.crates.contains(&krate)
                }
                _ => false,
            };
            if names {
                problems.push(format!(
                    "the data of `{}` and the spec of {:?} describe `{}`",
                    function.library.name, spec.target, function.symbol
                ));
            }
        }
    }
    let mut bound: FxHashSet<&'static str> = FxHashSet::default();
    for &krate in tcx.crates(()) {
        let crate_name = tcx.crate_name(krate);
        for module in tcx.foreign_modules(krate).values() {
            for &item in &module.foreign_items {
                if tcx.def_kind(item) != DefKind::Fn {
                    continue;
                }
                let Some(function) = index.c_library_function(item) else {
                    continue;
                };
                checked += 1;
                if function.library.crates.contains(&crate_name.as_str()) {
                    bound.insert(function.library.name);
                }
                let instance = Instance::new_raw(item, GenericArgs::identity_for_item(tcx, item));
                if index.model(instance).is_some()
                    || (function.effect != CEffect::HeapFree && index.has_purity_rule(item))
                {
                    problems.push(format!(
                        "a spec contradicts the data of `{}` on `{}`",
                        function.library.name,
                        tcx.def_path_str(item)
                    ));
                }
            }
        }
    }
    for library in c_libraries()
        .iter()
        .filter(|library| library.holds_on(libc))
    {
        let loaded = library
            .crates
            .iter()
            .any(|name| !resolver.crates_named(name).is_empty());
        if loaded && !bound.contains(library.name) {
            problems.push(format!(
                "the data of `{}` matches no declaration of {:?}",
                library.name, library.crates
            ));
        }
    }
    SelfCheck {
        name: "C library data".to_owned(),
        checked,
        problems,
    }
}

/// The kind of result of a model: specs of different kinds of one item combine, two of one kind
/// conflict.
const fn kind(model: Model) -> u8 {
    match model {
        Model::Terminal { .. } | Model::Semantic(_) | Model::Omitted => 0,
        Model::Pure(_) | Model::BodyDecides | Model::Panic => 1,
        Model::Extended(_) => 2,
    }
}

/// The resolution of the specs for the self-check.
struct Checker<'a, 'tcx> {
    tcx: TyCtxt<'tcx>,
    resolver: &'a PathResolver<'a, 'tcx>,
    index: &'a ModelIndex<'a, 'tcx>,
    definitions: &'a Definitions<'tcx>,
}

impl Checker<'_, '_> {
    /// Whether the self-check covers `target`: the crate of its first path is loaded, as the
    /// crates of the standard library and those that `std` depends on (`hashbrown`, `libc`) are;
    /// a spec of another crate (`parking_lot`) is left out.
    fn is_checked(&self, target: ModelTarget) -> bool {
        let path = match target {
            ModelTarget::Item(path)
            | ModelTarget::ImplMethod { trait_: path, .. }
            | ModelTarget::Module { path, .. }
            | ModelTarget::Named { scope: path, .. }
            | ModelTarget::Foreign { krate: path, .. }
            | ModelTarget::Crate(path)
            | ModelTarget::TypeMethods {
                self_ty: TyPattern::Adt(path),
                ..
            }
            | ModelTarget::InherentMethod {
                self_ty: TyPattern::Adt(path),
                ..
            } => path,
            ModelTarget::InherentMethod { .. } => "core",
            ModelTarget::TypeMethods { .. } | ModelTarget::LinkSymbol(_) => return true,
        };
        let first = path.split("::").next().unwrap_or(path);
        !self.resolver.crates_named(first).is_empty()
    }

    /// The items that `spec`, at `at` of [`ModelIndex::specs`], describes and that the
    /// duplicate, guard and index checks read (the exact items; none for a scoped spec, whose
    /// scope must hold a function that the index matches to it), or why it resolves to nothing.
    fn items(&self, at: usize, spec: &ModelSpec) -> Result<SmallVec<[DefId; 2]>, String> {
        if let Model::Pure(PureCondition::FirstArgAdt(path)) = spec.model {
            self.resolve(path)?;
        }
        match spec.target {
            ModelTarget::Item(path) => self.resolve(path),
            ModelTarget::InherentMethod { self_ty, method } => {
                let items = self.inherent_methods(self_ty, Symbol::intern(method))?;
                if items.is_empty() {
                    return Err(format!("names no inherent method `{method}`"));
                }
                Ok(items)
            }
            ModelTarget::ImplMethod {
                trait_,
                method,
                self_ty,
                trait_args,
            } => self.impl_methods(trait_, Symbol::intern(method), self_ty, trait_args),
            ModelTarget::Module {
                path,
                except,
                trait_impls,
            } => {
                let scopes = self.scope(path)?;
                // A module that only re-exports (`core::simd`) defines no function.
                self.named_functions(at, &scopes, NamePattern::Prefix(""))?;
                for item in except {
                    self.resolve(item)?;
                }
                self.trait_impls(trait_impls)?;
                Ok(SmallVec::new())
            }
            ModelTarget::TypeMethods {
                self_ty,
                trait_impls,
            } => {
                self.pattern(self_ty)?;
                self.trait_impls(trait_impls)?;
                self.type_methods(at, self_ty)?;
                Ok(SmallVec::new())
            }
            ModelTarget::Named { scope, name } => {
                let scopes = self.scope(scope)?;
                self.named_functions(at, &scopes, name)?;
                Ok(SmallVec::new())
            }
            ModelTarget::Foreign { krate, name } => {
                let name = Symbol::intern(name);
                let items: SmallVec<[DefId; 2]> = self
                    .resolver
                    .crates_named(krate)
                    .into_iter()
                    .flat_map(|cnum| self.tcx.foreign_modules(cnum).values())
                    .flat_map(|module| module.foreign_items.iter().copied())
                    .filter(|&item| self.tcx.opt_item_name(item) == Some(name))
                    .collect();
                if items.is_empty() {
                    return Err(format!("names no foreign function of `{krate}`"));
                }
                Ok(items)
            }
            // Any crate may declare a function of a symbol.
            ModelTarget::LinkSymbol(_) | ModelTarget::Crate(_) => Ok(SmallVec::new()),
        }
    }

    /// The items at `path`, a confirmed child for an item that the metadata does not list.
    fn resolve(&self, path: &'static str) -> Result<SmallVec<[DefId; 2]>, String> {
        let items = match self.resolver.resolve(path) {
            Resolved::Items(items) => items,
            Resolved::Child { parents, name } => self.definitions.children(&parents, name),
            Resolved::Nothing => SmallVec::new(),
        };
        if items.is_empty() {
            return Err(format!("resolves `{path}` to nothing"));
        }
        Ok(items)
    }

    /// The modules, crate roots or functions at `path`, which define the items of a scope.
    fn scope(&self, path: &'static str) -> Result<SmallVec<[DefId; 2]>, String> {
        let items = self.resolve(path)?;
        if items.iter().any(|&item| {
            !matches!(
                self.tcx.def_kind(item),
                DefKind::Mod | DefKind::Fn | DefKind::AssocFn
            )
        }) {
            return Err(format!("names `{path}`, which is no module or function"));
        }
        Ok(items)
    }

    /// Checks that the paths of `trait_impls` name traits.
    fn trait_impls(&self, trait_impls: TraitImpls) -> Result<(), String> {
        let TraitImpls::Only(traits) = trait_impls else {
            return Ok(());
        };
        for &path in traits {
            if !self
                .resolve(path)?
                .iter()
                .any(|&item| self.tcx.def_kind(item) == DefKind::Trait)
            {
                return Err(format!("names `{path}`, which is no trait"));
            }
        }
        Ok(())
    }

    /// Resolves the paths of `pattern`.
    fn pattern(&self, pattern: TyPattern) -> Result<(), String> {
        match pattern {
            TyPattern::Adt(path) | TyPattern::Dyn(path) => self.resolve(path).map(drop),
            TyPattern::AdtOf(path, inner) => {
                self.resolve(path)?;
                self.pattern(*inner)
            }
            TyPattern::Ref(inner) | TyPattern::Slice(inner) | TyPattern::Array(inner) => {
                self.pattern(*inner)
            }
            TyPattern::Any | TyPattern::Str | TyPattern::Prim(_) | TyPattern::Param => Ok(()),
        }
    }

    /// The inherent methods named `method` of the types of `self_ty`, in their own crate or in
    /// another (`alloc` adds methods to `str` and to `core::wtf8::Wtf8`).
    fn inherent_methods(
        &self,
        self_ty: TyPattern,
        method: Symbol,
    ) -> Result<SmallVec<[DefId; 2]>, String> {
        let tcx = self.tcx;
        let mut impls: Vec<DefId> = Vec::new();
        match self_ty {
            TyPattern::Str => impls.extend(tcx.incoherent_impls(SimplifiedType::Str)),
            TyPattern::Slice(_) => impls.extend(tcx.incoherent_impls(SimplifiedType::Slice)),
            TyPattern::Array(_) => impls.extend(tcx.incoherent_impls(SimplifiedType::Array)),
            TyPattern::Prim(name) => {
                let prim = primitive(name).ok_or_else(|| format!("names no primitive `{name}`"))?;
                impls.extend(tcx.incoherent_impls(prim));
            }
            TyPattern::Adt(path) => {
                for adt in self.resolve(path)? {
                    impls.extend(tcx.inherent_impls(adt));
                    impls.extend(tcx.incoherent_impls(SimplifiedType::Adt(adt)));
                }
            }
            _ => return Err("names a type pattern without inherent impls".to_owned()),
        }
        Ok(impls
            .into_iter()
            .flat_map(|impl_id| {
                tcx.associated_items(impl_id)
                    .filter_by_name_unhygienic(method)
                    .map(|item| item.def_id)
            })
            .collect())
    }

    /// The methods named `method` of the impls of the trait at `trait_` whose trait reference
    /// fits `self_ty` and `trait_args`; an error when the trait has no such method or no such
    /// impl.
    fn impl_methods(
        &self,
        trait_: &'static str,
        method: Symbol,
        self_ty: TyPattern,
        trait_args: &[TyPattern],
    ) -> Result<SmallVec<[DefId; 2]>, String> {
        let tcx = self.tcx;
        self.pattern(self_ty)?;
        for &arg in trait_args {
            self.pattern(arg)?;
        }
        let mut items = SmallVec::new();
        let mut fitting_impls = 0;
        // The path of a derived trait also names its derive macro.
        let trait_ids: SmallVec<[DefId; 2]> = self
            .resolve(trait_)?
            .into_iter()
            .filter(|&item| tcx.def_kind(item) == DefKind::Trait)
            .collect();
        if trait_ids.is_empty() {
            return Err(format!("names `{trait_}`, which is no trait"));
        }
        for trait_id in trait_ids {
            if tcx
                .associated_items(trait_id)
                .filter_by_name_unhygienic(method)
                .next()
                .is_none()
            {
                return Err(format!("names no method `{method}` of `{trait_}`"));
            }
            for impl_id in tcx.all_impls(trait_id) {
                let trait_ref = tcx
                    .impl_trait_ref(impl_id)
                    .instantiate_identity()
                    .skip_normalization();
                let fit = self.index.fit_trait_ref(self_ty, trait_args, trait_ref);
                if fit == Fit::No {
                    continue;
                }
                fitting_impls += 1;
                if fit == Fit::Yes {
                    items.extend(
                        tcx.associated_items(impl_id)
                            .filter_by_name_unhygienic(method)
                            .map(|item| item.def_id),
                    );
                }
            }
        }
        if fitting_impls == 0 {
            return Err(format!("names no impl of `{trait_}` for {self_ty:?}"));
        }
        Ok(items)
    }

    /// Checks that a function below one of `scopes` has a name of `name` and that the index
    /// matches one of them to the spec at `at` of [`ModelIndex::specs`].
    fn named_functions(
        &self,
        at: usize,
        scopes: &[DefId],
        name: NamePattern,
    ) -> Result<(), String> {
        let tcx = self.tcx;
        let crates: FxHashSet<CrateNum> = scopes.iter().map(|scope| scope.krate).collect();
        let mut found = false;
        let mut matched = false;
        for krate in crates {
            self.definitions.each(krate, |def_id, _, def_name| {
                if matched
                    || !matches!(tcx.def_kind(def_id), DefKind::Fn | DefKind::AssocFn)
                    || !def_name.is_some_and(|def_name| name_fits(name, def_name.as_str()))
                {
                    return;
                }
                let mut current = def_id;
                while let Some(parent) = tcx.opt_parent(current) {
                    if scopes.contains(&parent) {
                        found = true;
                        matched = self.index.describes(at, def_id);
                        return;
                    }
                    current = parent;
                }
            });
        }
        match (found, matched) {
            (_, true) => Ok(()),
            (true, false) => Err("covers functions that the index does not match to it".to_owned()),
            (false, false) => Err(format!("covers no function of {name:?}")),
        }
    }

    /// Checks that the index matches an inherent method of the type of `self_ty`, when it has
    /// one, to the spec at `at` of [`ModelIndex::specs`].
    fn type_methods(&self, at: usize, self_ty: TyPattern) -> Result<(), String> {
        let TyPattern::Adt(path) = self_ty else {
            return Ok(());
        };
        let tcx = self.tcx;
        let mut methods = self
            .resolve(path)?
            .into_iter()
            .flat_map(|adt| tcx.inherent_impls(adt).iter().copied())
            .flat_map(|impl_id| tcx.associated_item_def_ids(impl_id).iter().copied())
            .filter(|&item| tcx.def_kind(item) == DefKind::AssocFn)
            .peekable();
        if methods.peek().is_none() || methods.any(|method| self.index.describes(at, method)) {
            Ok(())
        } else {
            Err("covers methods that the index does not match to it".to_owned())
        }
    }
}
