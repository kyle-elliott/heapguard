//! Shared compiler-query and MIR helpers internal to `heapguard-rustc`.

use heapguard_analysis::{FunctionNode, LocalEffectFact};
use heapguard_models::AbstractSize;
use heapguard_report::CachedFunctionSummary;
use rustc_hash::{FxHashMap, FxHasher};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{CrateNum, DefId, LOCAL_CRATE};
use rustc_hir::{CoroutineKind, ItemKind};
use rustc_middle::mir::{self, Body, Operand, Place};
use rustc_middle::ty::{
    self, AliasTyKind, EarlyBinder, GenericArgs, Instance, IsRigid, Ty, TyCtxt, TyKind,
    TypeSuperVisitable, TypeVisitable, TypeVisitableExt, TypeVisitor, TypingEnv, Unnormalized,
};
use rustc_span::{FileName, RemapPathScopeComponents, Symbol, sym};
use std::cell::RefCell;
use std::fmt::Write;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

/// A crate of the compiler's sysroot whose items the analysis knows by their own crate: the
/// standard library (`core`, `alloc`, `std`) and `proc_macro`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SysrootCrate {
    /// `core`.
    Core,
    /// `alloc`.
    Alloc,
    /// `std`.
    Std,
    /// `proc_macro`.
    ProcMacro,
}

impl SysrootCrate {
    /// Every sysroot crate.
    const ALL: [Self; 4] = [Self::Core, Self::Alloc, Self::Std, Self::ProcMacro];

    /// The sysroot crate that `krate` is, if any.
    pub(crate) fn of(tcx: TyCtxt<'_>, krate: CrateNum) -> Option<Self> {
        let name = tcx.crate_name(krate);
        Self::ALL.into_iter().find(|sysroot| sysroot.name() == name)
    }

    /// The name of the crate.
    pub(crate) fn name(self) -> Symbol {
        match self {
            Self::Core => sym::core,
            Self::Alloc => sym::alloc,
            Self::Std => sym::std,
            Self::ProcMacro => sym::proc_macro,
        }
    }

    /// Whether the crate belongs to the standard library: any but `proc_macro`.
    pub(crate) fn is_stdlib(self) -> bool {
        self != Self::ProcMacro
    }
}

/// Returns true if `def_id` belongs to `core`, `alloc`, or `std`.
pub(crate) fn is_stdlib_crate(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    SysrootCrate::of(tcx, def_id.krate).is_some_and(SysrootCrate::is_stdlib)
}

/// Returns true if `krate` is one of the [`SysrootCrate`]s.
pub(crate) fn is_sysroot_crate(tcx: TyCtxt<'_>, krate: CrateNum) -> bool {
    SysrootCrate::of(tcx, krate).is_some()
}

/// Returns true if `def_id` belongs to `core` or `std`.
pub(crate) fn is_core_or_std_crate(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    matches!(
        SysrootCrate::of(tcx, def_id.krate),
        Some(SysrootCrate::Core | SysrootCrate::Std)
    )
}

/// Returns true if `def_id` belongs to `alloc` or `std`.
pub(crate) fn is_alloc_or_std_crate(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    matches!(
        SysrootCrate::of(tcx, def_id.krate),
        Some(SysrootCrate::Alloc | SysrootCrate::Std)
    )
}

/// Returns true if `def_id` cannot be named or written from outside its defining crate
/// (any item of a local binary, a non-exported local library item, or a non-public external item).
pub(crate) fn is_private_in_defining_crate(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    if let Some(local_id) = def_id.as_local() {
        tcx.entry_fn(()).is_some() || !tcx.effective_visibilities(()).is_exported(local_id)
    } else {
        !tcx.visibility(def_id).is_public()
    }
}

/// Returns true if `adt` is `Box`, `Arc`, or `Rc`.
pub(crate) fn is_smart_ptr_adt(tcx: TyCtxt<'_>, adt: ty::AdtDef<'_>) -> bool {
    adt.is_box()
        || tcx.is_diagnostic_item(sym::Arc, adt.did())
        || tcx.is_diagnostic_item(sym::Rc, adt.did())
}

/// Returns true if `adt_did` is `std::sync::LazyLock` or `core::cell::LazyCell`.
pub(crate) fn is_lazy_cell_adt(tcx: TyCtxt<'_>, adt_did: DefId) -> bool {
    is_core_or_std_crate(tcx, adt_did)
        && tcx
            .opt_item_name(adt_did)
            .is_some_and(|n| matches!(n.as_str(), "LazyLock" | "LazyCell"))
}

/// Returns true if `adt_did` is `core::fmt::Formatter` (or its `std` re-export).
pub(crate) fn is_formatter_adt(tcx: TyCtxt<'_>, adt_did: DefId) -> bool {
    is_core_or_std_crate(tcx, adt_did)
        && tcx
            .opt_item_name(adt_did)
            .is_some_and(|n| n.as_str() == "Formatter")
}

/// Canonical cache key (`<crate><verbose_def_path>`) invariant across `pub use` re-exports.
pub(crate) fn canonical_def_key(tcx: TyCtxt<'_>, def_id: DefId) -> String {
    let krate = tcx.crate_name(def_id.krate);
    let path = tcx.def_path(def_id).to_string_no_crate_verbose();
    format!("{krate}{path}")
}

/// Returns true if `kind` is a function/method/closure/coroutine that owns an analyzable MIR body.
pub(crate) fn is_analyzable_body_kind(kind: DefKind) -> bool {
    matches!(
        kind,
        DefKind::Fn | DefKind::AssocFn | DefKind::Closure | DefKind::SyntheticCoroutineBody
    )
}

/// Returns true if `def_id` is a function/method/closure/coroutine with available MIR.
pub(crate) fn is_analyzable_body_owner(tcx: TyCtxt<'_>, def_id: DefId) -> bool {
    tcx.is_mir_available(def_id) && is_analyzable_body_kind(tcx.def_kind(def_id))
}

/// Returns true if `value` contains no generic parameters, inference variables, placeholders,
/// escaping bound variables, or type errors — so it is safe to evaluate or query under
/// `TypingEnv::fully_monomorphized()`.
pub(crate) fn is_concrete_monomorphic<'tcx, T: TypeVisitable<TyCtxt<'tcx>>>(value: T) -> bool {
    !value.has_param()
        && !value.has_infer()
        && !value.has_placeholders()
        && !value.has_escaping_bound_vars()
        && !value.references_error()
}

/// The crates of the session whose items the compiler prints alike, because their paths start
/// with the same name. Two crates of one name: two versions of one crate, or a crate that the
/// standard library depends on (`hashbrown`, `libc`) and its release on crates.io, whose items
/// the compiler prints by the name of their crate (`foo::make`, kyle-elliott/heapguard#66). The
/// local crate, when an item at its root has the name of a loaded crate: the compiler prints the
/// items of the local crate without its name, from their item at the root, so the `make` of a
/// local `mod dep` prints like the `make` of the crate `dep` (kyle-elliott/heapguard#73). A crate
/// that the local crate renames at its root (`extern crate foo as bar;`) prints by that name too.
/// The items of the other crate tell the two apart: the local crate keeps its keys.
#[derive(Debug, Default)]
pub(crate) struct SharedCrates {
    /// The identity of each such crate other than the local one ([`crate_identity`]).
    ids: FxHashMap<CrateNum, u64>,
    /// Whether the items of the local crate print like those of another crate.
    local: bool,
    /// Each name that starts the paths of such crates, with a trailing `::`, once.
    prefixes: Vec<String>,
    /// Whether the path of each item of such a crate that a key named so far starts with a name
    /// of `prefixes`: one that prints through another crate (`std::option::Option` of `core`)
    /// prints like no item of another crate of the name.
    named_alike: RefCell<FxHashMap<DefId, bool>>,
}

impl SharedCrates {
    /// The crates of `tcx` whose items print like those of another one.
    pub(crate) fn new(tcx: TyCtxt<'_>) -> Self {
        let mut crates: Vec<(Symbol, CrateNum)> = tcx
            .crates(())
            .iter()
            .map(|&krate| (tcx.crate_name(krate), krate))
            .collect();
        // The names of the items at the root of the local crate, which start the paths of its
        // items: a `use` and a macro start none, and an `extern crate` names another crate.
        let mut local = Vec::new();
        for &id in tcx.hir_root_module().item_ids {
            let item = tcx.hir_item(id);
            match item.kind {
                ItemKind::Use(..) | ItemKind::Macro(..) => {}
                ItemKind::ExternCrate(_, ident) => crates.extend(
                    tcx.extern_mod_stmt_cnum(item.owner_id.def_id)
                        .filter(|&krate| krate != LOCAL_CRATE)
                        .map(|krate| (ident.name, krate)),
                ),
                // The compiler prints a foreign item without its block.
                ItemKind::ForeignMod { items, .. } => local.extend(
                    items
                        .iter()
                        .map(|&foreign| tcx.hir_foreign_item(foreign).ident.name),
                ),
                ref kind => local.extend(kind.ident().map(|ident| ident.name)),
            }
        }
        crates.sort_unstable();
        crates.dedup();
        let loaded = crates.len();
        for name in local {
            if crates[..loaded]
                .binary_search_by(|(other, _)| other.cmp(&name))
                .is_ok()
            {
                crates.push((name, LOCAL_CRATE));
            }
        }
        if crates.len() > loaded {
            crates.sort_unstable();
            crates.dedup();
        }
        let mut shared = Self::default();
        // The root file of each such crate, and how many of its last components tell it apart
        // from the other crates of each of its names; `None` when one of them has that file.
        let mut ends: FxHashMap<CrateNum, (PathBuf, Option<usize>)> = FxHashMap::default();
        for group in crates.chunk_by(|a, b| a.0 == b.0) {
            let [(name, _), _, ..] = group else {
                continue;
            };
            shared.prefixes.push(format!("{name}::"));
            // The local crate sorts first.
            let group = match group {
                [(_, LOCAL_CRATE), others @ ..] => {
                    shared.local = true;
                    others
                }
                _ => group,
            };
            let roots: Vec<PathBuf> = group
                .iter()
                .map(|&(_, krate)| root_file(tcx, krate))
                .collect();
            for (index, (&(_, krate), root)) in group.iter().zip(&roots).enumerate() {
                let others = roots
                    .iter()
                    .enumerate()
                    .filter(|&(other, _)| other != index)
                    .map(|(_, other)| other.as_path());
                let end = distinct_end(root, others);
                let known = ends.entry(krate).or_insert_with(|| (root.clone(), Some(1)));
                known.1 = known.1.zip(end).map(|(known, end)| known.max(end));
            }
        }
        shared.ids = ends
            .into_iter()
            .map(|(krate, (root, end))| (krate, crate_identity(tcx, krate, &root, end)))
            .collect();
        shared
    }

    /// Whether `name`, a printed path, may name an item of such a crate.
    fn may_name(&self, name: &str) -> bool {
        self.prefixes
            .iter()
            .any(|prefix| starts_a_path(name, prefix))
    }

    /// Whether `def_path` prints the path of `did`, an item of such a crate, by a name that it
    /// shares with another crate.
    fn names_alike(&self, did: DefId, def_path: &dyn Fn(DefId) -> String) -> bool {
        if let Some(&alike) = self.named_alike.borrow().get(&did) {
            return alike;
        }
        let alike = self.may_name(&def_path(did));
        self.named_alike.borrow_mut().insert(did, alike);
        alike
    }
}

/// Whether `prefix` (`log::`) starts a path in `text`: at the start of `text` or after a
/// character that ends no identifier and no path segment (`<`, ` `, `&`, `(`, `@` of a closure;
/// not `::`, `'` of a lifetime or `#` of `{closure#0}`). The path of an item of a crate starts
/// with the name of the crate, so `log::` in `catalog::` or `x::log::` names none.
fn starts_a_path(text: &str, prefix: &str) -> bool {
    text.match_indices(prefix).any(|(at, _)| {
        text.as_bytes()[..at].last().is_none_or(|&byte| {
            !(byte.is_ascii_alphanumeric()
                || byte == b'_'
                || !byte.is_ascii()
                || matches!(byte, b':' | b'\'' | b'#'))
        })
    })
}

/// What the hash of a path ([`unprinted_identity`]) takes for an item of the local crate when the
/// local crate prints its items like another crate: no crate identity, only the place of the item
/// among the items of that other crate. Any value but those identities and 0 does: a hash starts
/// at 0, which a 0 would leave as it is.
const LOCAL_ITEM: u64 = 1;

/// The path of the root source file of `krate` as its crate records it: absolute, after the
/// remapping of its paths (`/rustc/<commit>/library/std/src/lib.rs` for the standard library).
fn root_file(tcx: TyCtxt<'_>, krate: CrateNum) -> PathBuf {
    match tcx
        .sess
        .source_map()
        .span_to_filename(tcx.def_span(krate.as_def_id()))
    {
        FileName::Real(name) => name
            .embeddable_name(RemapPathScopeComponents::DIAGNOSTICS)
            .1
            .to_path_buf(),
        name => PathBuf::from(name.prefer_remapped_unconditionally().to_string()),
    }
}

/// How many components at the end of the path `root` tell it apart from each of `others`, at
/// least one: one more than it shares with any of them, or all of `root` when that is the end of
/// another. `None` when one of `others` is `root`.
fn distinct_end<'a>(root: &Path, mut others: impl Iterator<Item = &'a Path>) -> Option<usize> {
    let len = root.components().count();
    others.try_fold(1, |end, other| {
        let common = root
            .components()
            .rev()
            .zip(other.components().rev())
            .take_while(|(a, b)| a == b)
            .count();
        (common < len.max(other.components().count())).then(|| end.max(common + 1).min(len))
    })
}

/// The identity of `krate` in a key: a hash of the last `end` components of `root`, its root
/// source file, which tell it apart from the other crates that print alike
/// (`hashbrown-0.14.5/src/lib.rs`, `foo1/src/lib.rs`). Neither the build of HeapGuard, the
/// `-C metadata` of the crate nor the directory of the checkout changes it; a stable crate id
/// would change with each (kyle-elliott/heapguard#71). Only a crate whose root file is that of
/// another crate (`end` is `None`) falls back to its stable crate id.
fn crate_identity(tcx: TyCtxt<'_>, krate: CrateNum, root: &Path, end: Option<usize>) -> u64 {
    match end {
        Some(end) => path_end_hash(root, end),
        None => tcx.stable_crate_id(krate).as_u64(),
    }
}

/// The hash of the last `end` components of the path `root`, the same on every host.
fn path_end_hash(root: &Path, end: usize) -> u64 {
    let mut hasher = FxHasher::default();
    let components = root.components();
    for component in components.clone().skip(components.count() - end) {
        component
            .as_os_str()
            .to_string_lossy()
            .as_ref()
            .hash(&mut hasher);
    }
    hasher.finish()
}

/// What `name`, the printed path of `def_id` with `args`, leaves out of the identity of the
/// instance: the hash of the identities of the crates of its items whose paths print like those
/// of another crate ([`SharedCrates`]), if any; and in `found`, each closure-like type of the
/// monomorphic `args` that the path prints alike for two types, in the order of the path, which
/// the caller names by its path. The compiler prints a local closure, coroutine or coroutine
/// closure by its span alone, without the generic arguments of its parent, and a closure that a
/// macro expands by the span in the macro: two instances whose arguments differ only in such
/// types print alike (kyle-elliott/heapguard#14). None for the path of a polymorphic instance:
/// those keep sharing a node, whose calls through type parameters stay unknown, while each
/// monomorphic instance gets one of its own. Neither for any other path: a path that tells its
/// function apart stays the key as it is. The hash covers only what the code determines, so the
/// same code gets the same keys under every build of HeapGuard and every `-C metadata`
/// (kyle-elliott/heapguard#71). `def_path` prints the path of an item as the key does.
pub(crate) fn unprinted_identity<'tcx>(
    tcx: TyCtxt<'tcx>,
    shared: &SharedCrates,
    def_path: &dyn Fn(DefId) -> String,
    name: &str,
    def_id: DefId,
    args: GenericArgs<'tcx>,
    found: &mut Vec<Ty<'tcx>>,
) -> Option<FxHasher> {
    let mut visitor = UnprintedIdentity::new(tcx, shared, def_path, name, args.has_param(), found)?;
    visitor.visit_def(def_id);
    // The path of a closure shows the arguments of its parent, which determine the others.
    let printed = if tcx.is_closure_like(def_id) {
        &args.as_slice()[..tcx.generics_of(def_id).parent_count]
    } else {
        args.as_slice()
    };
    visitor.visit_args(printed);
    visitor.hasher
}

/// What `name`, which prints `ty`, leaves out of the identity of `ty`; see
/// [`unprinted_identity`].
pub(crate) fn unprinted_ty_identity<'tcx>(
    tcx: TyCtxt<'tcx>,
    shared: &SharedCrates,
    def_path: &dyn Fn(DefId) -> String,
    name: &str,
    ty: Ty<'tcx>,
    found: &mut Vec<Ty<'tcx>>,
) -> Option<FxHasher> {
    let mut visitor = UnprintedIdentity::new(tcx, shared, def_path, name, ty.has_param(), found)?;
    ty.visit_with(&mut visitor);
    visitor.hasher
}

/// Appends `#` and `hash`, a hash of what a path leaves out ([`unprinted_identity`]), to `name`.
pub(crate) fn push_identity_hash(name: &mut String, hash: u64) {
    let _ = write!(name, "#{hash:016x}");
}

/// The visitor of [`unprinted_identity`].
struct UnprintedIdentity<'a, 'tcx> {
    tcx: TyCtxt<'tcx>,
    /// Finds the local closure-like types that the path prints alike.
    closures: bool,
    /// The crates whose items the path prints alike, when it may name one.
    shared: Option<&'a SharedCrates>,
    /// Prints the path of an item as the key does.
    def_path: &'a dyn Fn(DefId) -> String,
    /// The hash of the crates found so far; `None` before the first.
    hasher: Option<FxHasher>,
    /// The items of the local crate found before the first crate, when the local crate prints
    /// its items like another: their places tell apart two paths that name the same items of
    /// both crates in other places.
    local_items: u32,
    /// Receives each closure-like type found.
    found: &'a mut Vec<Ty<'tcx>>,
}

impl<'tcx> TypeVisitor<TyCtxt<'tcx>> for UnprintedIdentity<'_, 'tcx> {
    fn visit_ty(&mut self, ty: Ty<'tcx>) {
        match *ty.kind() {
            TyKind::Adt(adt, _) => {
                self.visit_def(adt.did());
                ty.super_visit_with(self);
            }
            TyKind::FnDef(did, _) => {
                self.visit_def(did);
                ty.super_visit_with(self);
            }
            TyKind::Foreign(did) => self.visit_def(did),
            TyKind::Dynamic(predicates, ..) => {
                for predicate in predicates {
                    self.visit_def(predicate.def_id());
                }
                ty.super_visit_with(self);
            }
            TyKind::Alias(_, alias) => {
                let (AliasTyKind::Projection { def_id }
                | AliasTyKind::Inherent { def_id }
                | AliasTyKind::Opaque { def_id }
                | AliasTyKind::Free { def_id }) = alias.kind;
                self.visit_def(def_id);
                ty.super_visit_with(self);
            }
            TyKind::Closure(did, args) => {
                self.visit_closure_like(ty, did, args.as_closure().parent_args(), true);
            }
            TyKind::Coroutine(did, args) => {
                // The compiler prints the body of an `async fn` by the path of the function.
                let by_span = !self
                    .tcx
                    .coroutine_kind(did)
                    .is_some_and(CoroutineKind::is_fn_like);
                self.visit_closure_like(ty, did, args.as_coroutine().parent_args(), by_span);
            }
            TyKind::CoroutineClosure(did, args) => {
                let args = args.as_coroutine_closure();
                self.visit_closure_like(ty, did, args.parent_args(), true);
            }
            // The arguments of a witness are those of the parent of its coroutine.
            TyKind::CoroutineWitness(did, args) => {
                self.visit_closure_like(ty, did, args.as_slice(), true);
            }
            _ => ty.super_visit_with(self),
        }
    }
}

impl<'a, 'tcx> UnprintedIdentity<'a, 'tcx> {
    /// The visitor of a path `name` whose arguments hold a type parameter when `has_param`; none
    /// when the path prints no local closure-like type of a monomorphic instance and names no
    /// crate of `shared`: most paths need no walk.
    fn new(
        tcx: TyCtxt<'tcx>,
        shared: &'a SharedCrates,
        def_path: &'a dyn Fn(DefId) -> String,
        name: &str,
        has_param: bool,
        found: &'a mut Vec<Ty<'tcx>>,
    ) -> Option<Self> {
        // Every closure-like type prints with `@`.
        let closures = !has_param && name.contains('@');
        let shared = shared.may_name(name).then_some(shared);
        (closures || shared.is_some()).then_some(Self {
            tcx,
            closures,
            shared,
            def_path,
            hasher: None,
            local_items: 0,
            found,
        })
    }

    fn visit_args(&mut self, args: &[ty::GenericArg<'tcx>]) {
        for arg in args {
            arg.visit_with(self);
        }
    }

    /// Hashes the identity of the crate of `did` when its items print like those of another and
    /// the path of `did` starts with that name, and the place of `did` when the local crate
    /// prints its items like another, once the hash covers a crate; and visits the types of the
    /// impl of `did`, if any, by which the compiler prints its path (`<dep::Thing as Size>::size`):
    /// one crate may implement a trait for two types that print alike.
    fn visit_def(&mut self, did: DefId) {
        let Some(shared) = self.shared else {
            return;
        };
        if let Some(&id) = shared.ids.get(&did.krate)
            && shared.names_alike(did, self.def_path)
        {
            let local_items = self.local_items;
            self.hasher
                .get_or_insert_with(|| {
                    let mut hasher = FxHasher::default();
                    for _ in 0..local_items {
                        hasher.write_u64(LOCAL_ITEM);
                    }
                    hasher
                })
                .write_u64(id);
        } else if shared.local && did.is_local() {
            match &mut self.hasher {
                Some(hasher) => hasher.write_u64(LOCAL_ITEM),
                None => self.local_items += 1,
            }
        }
        if let Some(impl_did) = self.tcx.impl_of_assoc(self.tcx.typeck_root_def_id(did)) {
            self.tcx.type_of(impl_did).skip_binder().visit_with(self);
            if let Some(trait_ref) = self.tcx.impl_opt_trait_ref(impl_did) {
                let trait_ref = trait_ref.skip_binder();
                self.visit_def(trait_ref.def_id);
                // The first argument is the type of the impl.
                self.visit_args(&trait_ref.args.as_slice()[1..]);
            }
        }
    }

    /// Visits the closure-like type `ty` of `did` with the arguments of its parent, which
    /// determine its signature and captures. The compiler prints an upstream one, and the body
    /// of an `async fn` (not `by_span`), with those arguments, and a local one by its span alone.
    fn visit_closure_like(
        &mut self,
        ty: Ty<'tcx>,
        did: DefId,
        parent_args: &[ty::GenericArg<'tcx>],
        by_span: bool,
    ) {
        self.visit_def(did);
        if !(by_span && did.is_local() && self.closures) {
            self.visit_args(parent_args);
        } else if self.span_prints_alike(did, parent_args) {
            // The caller names it by its path, which prints the arguments of its parent.
            self.found.push(ty);
        }
    }

    /// Whether the span of the local closure-like `did` may name more than one type: when the
    /// arguments of its parent hold a type or a constant, or when a macro expanded it (each
    /// expansion prints the span in the macro; an `async` desugaring keeps the span of its
    /// source).
    fn span_prints_alike(&self, did: DefId, parent_args: &[ty::GenericArg<'tcx>]) -> bool {
        if parent_args.iter().any(|arg| arg.as_region().is_none()) {
            return true;
        }
        let span = self.tcx.def_span(did);
        span.from_expansion() && span.desugaring_kind().is_none()
    }
}

/// Whether `inst` is a compiler intrinsic (`Intrinsic` or `LlvmIntrinsic`): its call allocates
/// nothing.
pub(crate) fn is_intrinsic(inst: Instance<'_>) -> bool {
    matches!(
        inst.def,
        ty::InstanceKind::Intrinsic(_) | ty::InstanceKind::LlvmIntrinsic(_)
    )
}

/// Unwraps a closure-to-fn-ptr shim (`InstanceKind::Shim` with first type argument
/// `TyKind::Closure(did, cargs)`) into its underlying closure `Instance`.
pub(crate) fn unwrap_closure_shim(inst: Instance<'_>) -> Instance<'_> {
    if matches!(inst.def, ty::InstanceKind::Shim(..))
        && let Some(first_ty) = inst.args.types().next()
        && let TyKind::Closure(closure_did, closure_args) = first_ty.kind()
    {
        Instance::new_raw(*closure_did, *closure_args)
    } else {
        inst
    }
}

/// Instantiate and normalize a MIR type inside `instance`.
pub(crate) fn instantiate_ty<'tcx>(
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
    typing_env: TypingEnv<'tcx>,
    ty: Ty<'tcx>,
) -> Option<Ty<'tcx>> {
    instance
        .try_instantiate_mir_and_normalize_erasing_regions(
            tcx,
            typing_env,
            EarlyBinder::bind(tcx, ty),
        )
        .ok()
}

/// The `Self` type of the trait object that the unsizing coercion of `source` to `target` makes:
/// the type that becomes `dyn Trait` ([`unsized_pointees`]). `None` when the coercion makes no
/// trait object of a concrete type: an unsizing to a slice or `str`, or of a trait object to
/// another.
pub(crate) fn unsized_self_ty<'tcx>(source: Ty<'tcx>, target: Ty<'tcx>) -> Option<Ty<'tcx>> {
    unsized_pointees(source, target)
        .and_then(|(source, _)| (!matches!(source.kind(), TyKind::Dynamic(..))).then_some(source))
}

/// The type that the unsizing coercion of `source` to `target` makes a trait object of, and that
/// trait object, found by walking both pointer types in step down to the `dyn` (`&F` and
/// `dyn Trait` for `&&F` to `&dyn Trait`, `F` for `Pin<Box<F>>` to `Pin<Box<dyn Trait>>`); the
/// first is itself a trait object for an upcast. `None` for an unsizing to a slice or `str`.
pub(crate) fn unsized_pointees<'tcx>(
    source: Ty<'tcx>,
    target: Ty<'tcx>,
) -> Option<(Ty<'tcx>, Ty<'tcx>)> {
    match (source.kind(), target.kind()) {
        (_, TyKind::Dynamic(..)) => Some((source, target)),
        (
            TyKind::Ref(_, source, _) | TyKind::RawPtr(source, _),
            TyKind::Ref(_, target, _) | TyKind::RawPtr(target, _),
        ) => unsized_pointees(*source, *target),
        (TyKind::Adt(source_adt, source_args), TyKind::Adt(target_adt, target_args))
            if source_adt == target_adt =>
        {
            let (source, target) = source_args
                .types()
                .zip(target_args.types())
                .find(|(source, target)| source != target)?;
            unsized_pointees(source, target)
        }
        _ => None,
    }
}

/// The polymorphic instance of `def_id`, whose arguments are its own parameters
/// (`GenericArgs::identity_for_item`), and the typing environment of its declaration, where those
/// parameters are in scope: the instance that stands for every instance of a generic function, a
/// generic impl's method that a call does not determine, or a trait's default method.
///
/// On a closure, the identity arguments make its kind, signature and upvar types raw parameters:
/// such an instance serves the analysis of the closure's own body, but not as a function value
/// whose signature a call matches.
pub(crate) fn polymorphic_instance(
    tcx: TyCtxt<'_>,
    def_id: DefId,
) -> (Instance<'_>, TypingEnv<'_>) {
    (
        Instance::new_raw(def_id, GenericArgs::identity_for_item(tcx, def_id)),
        TypingEnv::non_body_analysis(tcx, def_id),
    )
}

/// Whether `args` of `def_id` are the arguments of its [`polymorphic_instance`] up to their
/// regions, which a call erases: the instance of a call that stands for the definition itself
/// (`S::<'_>::copy` for `S::<'a>::copy`). Of a closure, coroutine or coroutine closure, the
/// arguments of its parent decide: they determine its signature and captures.
pub(crate) fn is_definition_up_to_regions<'tcx>(
    tcx: TyCtxt<'tcx>,
    def_id: DefId,
    args: GenericArgs<'tcx>,
) -> bool {
    let identity = GenericArgs::identity_for_item(tcx, def_id);
    let decisive = if tcx.is_closure_like(def_id) {
        tcx.generics_of(def_id).parent_count
    } else {
        identity.len()
    };
    args.len() == identity.len()
        && args
            .iter()
            .zip(identity.iter())
            .take(decisive)
            .all(|(arg, own)| {
                arg == own || (arg.as_region().is_some() && own.as_region().is_some())
            })
}

/// The typing environment of `inst` when it is a [`polymorphic_instance`] of a generic item: its
/// parameters belong to the declaration of `inst`, not to a caller's environment.
pub(crate) fn identity_instance_env<'tcx>(
    tcx: TyCtxt<'tcx>,
    inst: Instance<'tcx>,
) -> Option<TypingEnv<'tcx>> {
    (inst.args.has_param() && inst.args == GenericArgs::identity_for_item(tcx, inst.def_id()))
        .then(|| TypingEnv::non_body_analysis(tcx, inst.def_id()))
}

/// Selects `TypingEnv::fully_monomorphized()` when `args` is concrete/monomorphic, otherwise
/// `fallback_env`. Also returns whether `args` is monomorphic.
pub(crate) fn resolve_env<'tcx>(
    args: GenericArgs<'tcx>,
    fallback_env: TypingEnv<'tcx>,
) -> (TypingEnv<'tcx>, bool) {
    let is_mono = is_concrete_monomorphic(args);
    let env = if is_mono {
        TypingEnv::fully_monomorphized()
    } else {
        fallback_env
    };
    (env, is_mono)
}

/// The associated item of `trait_def_id` named `name`.
pub(crate) fn assoc_named(tcx: TyCtxt<'_>, trait_def_id: DefId, name: &str) -> Option<DefId> {
    tcx.associated_item_def_ids(trait_def_id)
        .iter()
        .copied()
        .find(|&def_id| tcx.item_name(def_id).as_str() == name)
}

/// Instantiated function signature of `instance` with bound regions erased.
pub(crate) fn instantiated_fn_sig<'tcx>(
    tcx: TyCtxt<'tcx>,
    instance: Instance<'tcx>,
) -> ty::FnSig<'tcx> {
    tcx.instantiate_bound_regions_with_erased(
        tcx.fn_sig(instance.def_id())
            .instantiate(tcx, instance.args)
            .skip_normalization(),
    )
}

/// Normalizes the associated-type projection `<self_ty>::item`, returning `None` if it remains an
/// unnormalized alias or fails to resolve.
pub(crate) fn normalize_projection<'tcx>(
    tcx: TyCtxt<'tcx>,
    typing_env: TypingEnv<'tcx>,
    assoc_item: DefId,
    self_ty: Ty<'tcx>,
) -> Option<Ty<'tcx>> {
    let proj = Ty::new_projection(tcx, IsRigid::No, assoc_item, [self_ty]);
    tcx.try_normalize_erasing_regions(typing_env, Unnormalized::new(proj))
        .ok()
        .filter(|normalized| !matches!(normalized.kind(), TyKind::Alias(..)))
}

/// Returns the `DefId` of a direct `FnDef` call operand.
pub(crate) fn call_fn_def_id(func: &Operand<'_>) -> Option<DefId> {
    if let Operand::Constant(c) = func
        && let TyKind::FnDef(def_id, _) = c.const_.ty().kind()
    {
        return Some(*def_id);
    }
    None
}

/// The predecessors of each block of `body`, by block index, over its normal edges: those between
/// blocks outside unwinding, so a cleanup block has no predecessor and is none.
pub(crate) fn normal_predecessors(body: &Body<'_>) -> Vec<Vec<usize>> {
    let blocks = &body.basic_blocks;
    let mut preds = vec![Vec::new(); blocks.len()];
    for (bb, data) in blocks.iter_enumerated() {
        if data.is_cleanup {
            continue;
        }
        for succ in data.terminator.successors() {
            if !blocks[succ].is_cleanup {
                preds[succ.as_usize()].push(bb.as_usize());
            }
        }
    }
    preds
}

/// Returns the plain `mir::Local` if `op` is a `Copy` or `Move` with no projections.
pub(crate) fn operand_plain_local(op: &Operand<'_>) -> Option<mir::Local> {
    match op {
        Operand::Copy(Place { local, projection }) | Operand::Move(Place { local, projection })
            if projection.is_empty() =>
        {
            Some(*local)
        }
        _ => None,
    }
}

/// Returns true if `place` has no projection or only a single leading dereference (`*_x`).
pub(crate) fn is_plain_or_deref_place(place: &Place<'_>) -> bool {
    place.projection.is_empty()
        || matches!(place.projection.as_slice(), [mir::ProjectionElem::Deref])
}

/// Extracts the constant length `N` of a fixed-size array type (`[T; N]` or `&[T; N]`).
pub(crate) fn const_array_len<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> Option<u64> {
    if let TyKind::Array(_, len_const) = ty.peel_refs().kind()
        && is_concrete_monomorphic(*len_const)
    {
        return len_const.try_to_target_usize(tcx);
    }
    None
}

/// Hydrates a `CallGraph` `FunctionNode` from a cross-crate or workspace-CHA cached summary,
/// preserving exact hot/cold effects, transitive call-edge depth, and `AllocationKind::Unknown`.
pub(crate) fn apply_cached_summary(node: &mut FunctionNode, cached: &CachedFunctionSummary) {
    node.is_model_derived = true;
    node.local_effects = cached.effects;
    node.local_hot_effects = cached.hot_effects;
    node.cached_call_edges = Some(cached.call_edges);
    node.local_extended |= cached.extended_effects;
    node.local_incomplete_reason = cached.incomplete_reason;
    if !cached.effects.is_allocation_free() {
        let (head_span, witness_tail) = cached.witness_tail();
        node.local_fact = Some(LocalEffectFact {
            kind: cached.effects.classify(cached.call_edges > 0),
            size: AbstractSize::Unknown,
            predicate: cached.predicate.clone(),
            head_span,
            witness_tail,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{distinct_end, path_end_hash, starts_a_path};
    use rustc_hash::FxHasher;
    use std::hash::Hasher;
    use std::path::{Path, PathBuf};

    #[test]
    fn a_crate_name_starts_a_path_only_as_its_first_segment() {
        for (text, expected) in [
            ("log::x", true),
            ("<log::X as T>::f", true),
            ("Vec<log::X>", true),
            ("f::<u8, log::X>", true),
            ("&log::X", true),
            ("&'a log::X", true),
            ("(u8, log::X)", true),
            ("[log::X; 2]", true),
            ("*const log::X", true),
            ("{closure@log::f::{closure#0}}", true),
            ("a::log::x", false),
            ("catalog::x", false),
            ("read_start_log::x", false),
            ("x::log::{closure#0}", false),
            ("élog::x", false),
            ("log", false),
        ] {
            assert_eq!(starts_a_path(text, "log::"), expected, "`{text}`");
        }
    }

    /// The hashes in keys hold their values from one build of HeapGuard to the next, which
    /// `diff` needs to pair the functions of two reports (kyle-elliott/heapguard#71): a newer
    /// hasher that changed them would fail here instead of changing the keys silently.
    #[test]
    fn a_key_hash_keeps_its_value() {
        let crate_hash = path_end_hash(Path::new("/home/a/foo-1.0.0/src/lib.rs"), 3);
        let mut key_hash = FxHasher::default();
        key_hash.write_u64(crate_hash);
        assert_eq!(
            (
                format!("{crate_hash:016x}"),
                format!("{:016x}", key_hash.finish())
            ),
            ("4eec3d405b383cad".to_owned(), "3a8a3b9885399235".to_owned())
        );
    }

    #[test]
    fn the_end_of_a_root_file_tells_its_crate_apart() {
        const REGISTRY: &str = "/home/a/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f";
        for (name, root, others, expected) in [
            (
                "two versions of crates.io: the directory of the package",
                format!("{REGISTRY}/foo-1.0.0/src/lib.rs"),
                vec![format!("{REGISTRY}/foo-2.0.0/src/lib.rs")],
                Some("foo-1.0.0/src/lib.rs"),
            ),
            (
                "one version in the standard library and on crates.io: their registries",
                "/cargo/registry/25cdd57fae9f0462/hashbrown-0.17.1/src/lib.rs".to_owned(),
                vec![format!("{REGISTRY}/hashbrown-0.17.1/src/lib.rs")],
                Some("25cdd57fae9f0462/hashbrown-0.17.1/src/lib.rs"),
            ),
            (
                "the most that another crate shares",
                "/w/a/foo/src/lib.rs".to_owned(),
                vec![
                    "/w/b/foo/src/lib.rs".to_owned(),
                    "/w/foo2/src/lib.rs".to_owned(),
                ],
                Some("a/foo/src/lib.rs"),
            ),
            (
                "a root file at the end of another's: all of it",
                "foo/src/lib.rs".to_owned(),
                vec!["/w/foo/src/lib.rs".to_owned()],
                Some("foo/src/lib.rs"),
            ),
            (
                "the root file of another crate: none",
                "/w/foo/src/lib.rs".to_owned(),
                vec!["/w/foo/src/lib.rs".to_owned()],
                None,
            ),
        ] {
            let root = Path::new(&root);
            let end = distinct_end(root, others.iter().map(Path::new));
            let tail = end.map(|end| {
                let skip = root.components().count() - end;
                root.components().skip(skip).collect::<PathBuf>()
            });
            assert_eq!(tail.as_deref(), expected.map(Path::new), "case `{name}`");
        }
    }
}
