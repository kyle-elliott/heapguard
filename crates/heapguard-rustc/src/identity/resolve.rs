//! The resolution of the paths that the models and the rules of the user write to the items they
//! name in the loaded crates: in canonical spelling (`std::io::Write`, which follows the re-export
//! of `core::io::Write`) or as a definition path (`std::sys::fs::hard_link`), once per path per
//! crate analysis.

use super::CrateNames;
use rustc_hash::FxHashMap;
use rustc_hir::def::{DefKind, Res};
use rustc_hir::def_id::{CrateNum, DefId, LOCAL_CRATE};
use rustc_middle::ty::fast_reject::SimplifiedType;
use rustc_middle::ty::{FloatTy, IntTy, TyCtxt, UintTy};
use rustc_span::{Symbol, sym};
use smallvec::SmallVec;
use std::cell::RefCell;

/// What a path names.
#[derive(Clone, Debug)]
pub(crate) enum Resolved {
    /// Items (all loaded crates of the first segment's name; `std::` also through `core` and
    /// `alloc` when `std` is not loaded).
    Items(SmallVec<[DefId; 2]>),
    /// An item that the metadata of its crate does not list (a private function such as
    /// `alloc::alloc::exchange_malloc`): a callee whose parent is one of `parents` and whose name
    /// is `name`.
    Child {
        /// The module or function that defines the item.
        parents: SmallVec<[DefId; 2]>,
        /// The name of the item.
        name: Symbol,
    },
    /// Nothing that the loaded crates hold.
    Nothing,
}

/// Resolves the paths of models and rules to items, once per path per crate analysis.
pub(crate) struct PathResolver<'a, 'tcx> {
    tcx: TyCtxt<'tcx>,
    crates: &'a CrateNames,
    /// Whether a path also names the items of the local crate: a dependency, whose summaries
    /// stand for the calls of the crates that see its items through the paths of the models and
    /// of the rules of the user.
    local: bool,
    /// The resolution of each path resolved so far.
    memo: RefCell<FxHashMap<&'static str, Resolved>>,
}

impl<'a, 'tcx> PathResolver<'a, 'tcx> {
    /// No path resolved yet; the paths name the items of the local crate when `local`.
    pub(crate) fn new(tcx: TyCtxt<'tcx>, crates: &'a CrateNames, local: bool) -> Self {
        Self {
            tcx,
            crates,
            local,
            memo: RefCell::default(),
        }
    }

    /// Whether the paths name the items of the local crate.
    pub(crate) fn names_local_crate(&self) -> bool {
        self.local
    }

    /// `path` in canonical spelling or as a definition path, without generic arguments: from each
    /// crate that its first segment names ([`Self::crates_named`]), or from the inherent impls of
    /// the primitive type that it names (`str`, `slice` for `[T]`, `array`, `u8`, …). Per
    /// segment, a module goes to its children of that name (any visibility that the metadata
    /// lists, any namespace, re-exports followed), a struct, enum, union or foreign type to the
    /// items of its inherent impls (and an enum to its variants), a trait to its associated
    /// items. The last segment under a module that lacks it, or under a function, names a
    /// [`Resolved::Child`].
    pub(crate) fn resolve(&self, path: &'static str) -> Resolved {
        if let Some(resolved) = self.memo.borrow().get(path) {
            return resolved.clone();
        }
        let resolved = self.resolve_uncached(path);
        self.memo.borrow_mut().insert(path, resolved.clone());
        resolved
    }

    /// The crates that a first segment names: those of its name, the local crate among them when
    /// the paths name its items, and for `std` when no crate of that name is loaded (a `no_std`
    /// crate), `core` and `alloc`.
    pub(crate) fn crates_named(&self, first: &str) -> SmallVec<[CrateNum; 2]> {
        let name = Symbol::intern(first);
        let mut named: SmallVec<[CrateNum; 2]> = self.crates.named(name).iter().copied().collect();
        if self.local && self.tcx.crate_name(LOCAL_CRATE) == name {
            named.push(LOCAL_CRATE);
        }
        if !named.is_empty() || first != sym::std.as_str() {
            return named;
        }
        [sym::core, sym::alloc]
            .into_iter()
            .flat_map(|name| self.crates.named(name).iter().copied())
            .collect()
    }

    /// [`Self::resolve`] without the memo.
    fn resolve_uncached(&self, path: &str) -> Resolved {
        let tcx = self.tcx;
        let mut segments = path.split("::");
        let Some(first) = segments.next() else {
            return Resolved::Nothing;
        };
        let rest: SmallVec<[Symbol; 8]> = segments.map(Symbol::intern).collect();
        let mut scopes: SmallVec<[DefId; 2]>;
        let mut names = rest.iter().copied();
        if let Some(primitive) = primitive(first) {
            let Some(method) = names.next() else {
                return Resolved::Nothing;
            };
            scopes = SmallVec::new();
            for &impl_block in tcx.incoherent_impls(primitive) {
                push_items(
                    &mut scopes,
                    tcx.associated_items(impl_block)
                        .filter_by_name_unhygienic(method)
                        .map(|item| item.def_id),
                );
            }
        } else {
            scopes = self
                .crates_named(first)
                .into_iter()
                .map(CrateNum::as_def_id)
                .collect();
        }
        let mut parents = SmallVec::new();
        let mut name = None;
        while let Some(segment) = names.next() {
            let last = names.len() == 0;
            let mut next = SmallVec::new();
            for &scope in &scopes {
                if !self.step(scope, segment, &mut next) && last {
                    parents.push(scope);
                }
            }
            scopes = next;
            name = Some(segment);
        }
        if !scopes.is_empty() {
            return Resolved::Items(scopes);
        }
        match name {
            Some(name) if !parents.is_empty() => Resolved::Child { parents, name },
            _ => Resolved::Nothing,
        }
    }

    /// Pushes the items that `name` names under `scope` to `out`. False when `scope` is a module
    /// that lacks the name, or a function, whose items the metadata does not list.
    fn step(&self, scope: DefId, name: Symbol, out: &mut SmallVec<[DefId; 2]>) -> bool {
        let tcx = self.tcx;
        match tcx.def_kind(scope) {
            DefKind::Mod => {
                let before = out.len();
                let children = match scope.as_local() {
                    Some(local) => tcx.module_children_local(local),
                    None => tcx.module_children(scope),
                };
                push_items(
                    out,
                    children
                        .iter()
                        .filter(|child| child.ident.name == name)
                        .filter_map(|child| match child.res {
                            Res::Def(_, def_id) => Some(def_id),
                            _ => None,
                        }),
                );
                out.len() > before
            }
            kind @ (DefKind::Struct | DefKind::Enum | DefKind::Union | DefKind::ForeignTy) => {
                if kind == DefKind::Enum {
                    push_items(
                        out,
                        tcx.adt_def(scope)
                            .variants()
                            .iter()
                            .filter(|variant| variant.name == name)
                            .map(|variant| variant.def_id),
                    );
                }
                for &impl_block in tcx.inherent_impls(scope) {
                    push_items(
                        out,
                        tcx.associated_items(impl_block)
                            .filter_by_name_unhygienic(name)
                            .map(|item| item.def_id),
                    );
                }
                true
            }
            DefKind::Trait => {
                push_items(
                    out,
                    tcx.associated_items(scope)
                        .filter_by_name_unhygienic(name)
                        .map(|item| item.def_id),
                );
                true
            }
            DefKind::Fn | DefKind::AssocFn => false,
            _ => true,
        }
    }
}

/// Pushes each of `items` that `out` does not hold yet.
fn push_items(out: &mut SmallVec<[DefId; 2]>, items: impl Iterator<Item = DefId>) {
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
}

/// The primitive type that a first segment names: its name, `slice` for `[T]`, `array` for
/// `[T; N]`.
pub(crate) fn primitive(name: &str) -> Option<SimplifiedType> {
    Some(match name {
        "str" => SimplifiedType::Str,
        "slice" => SimplifiedType::Slice,
        "array" => SimplifiedType::Array,
        "bool" => SimplifiedType::Bool,
        "char" => SimplifiedType::Char,
        "i8" => SimplifiedType::Int(IntTy::I8),
        "i16" => SimplifiedType::Int(IntTy::I16),
        "i32" => SimplifiedType::Int(IntTy::I32),
        "i64" => SimplifiedType::Int(IntTy::I64),
        "i128" => SimplifiedType::Int(IntTy::I128),
        "isize" => SimplifiedType::Int(IntTy::Isize),
        "u8" => SimplifiedType::Uint(UintTy::U8),
        "u16" => SimplifiedType::Uint(UintTy::U16),
        "u32" => SimplifiedType::Uint(UintTy::U32),
        "u64" => SimplifiedType::Uint(UintTy::U64),
        "u128" => SimplifiedType::Uint(UintTy::U128),
        "usize" => SimplifiedType::Uint(UintTy::Usize),
        "f16" => SimplifiedType::Float(FloatTy::F16),
        "f32" => SimplifiedType::Float(FloatTy::F32),
        "f64" => SimplifiedType::Float(FloatTy::F64),
        "f128" => SimplifiedType::Float(FloatTy::F128),
        _ => return None,
    })
}
