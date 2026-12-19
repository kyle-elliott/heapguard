//! The `std::` spelling of the items of `core` and `alloc`: an item whose own-crate path is a
//! visible public path is spelled `std::` and that path, as `std` re-exports it, whether or not the
//! analyzed crate loads `std`, except under the prefixes where `std` names another item or none.
//! The self-check of `cargo heapguard doctor` verifies the exceptions on the toolchain.

use super::{CrateNames, PathResolver, PublicPaths, Resolved};
use crate::rustc_util::SysrootCrate;
use heapguard_report::SelfCheck;
use rustc_hir::def::{DefKind, Res};
use rustc_hir::def_id::{CrateNum, DefId};
use rustc_middle::ty::TyCtxt;
use rustc_span::{Symbol, sym};
use smallvec::SmallVec;

/// The prefixes of the own-crate paths of the items of `core` and `alloc` that `std` does not
/// re-export at the same path on `nightly-2026-12-07`: `std::panicking` is a module of `std`
/// itself, so `core::panicking::panic_fmt` keeps `core::`. The self-check of `cargo heapguard
/// doctor` fails when the toolchain needs another list.
const STD_SPELLING_EXCEPTIONS: [&str; 23] = [
    "core::panicking",
    "core::f32::math",
    "core::f64::math",
    "core::offload",
    "core::slice::GetDisjointMutIndex",
    "core::slice::SlicePattern",
    "core::slice::SplitAsciiWhitespace",
    "core::profiling",
    "core::pat",
    "core::index",
    "core::contracts",
    "core::str::next_code_point",
    "core::str::utf8_char_width",
    "core::error::Source",
    "core::error::error_type_id",
    // `std::panic::PanicInfo` is the deprecated alias of `std::panic::PanicHookInfo`.
    "core::panic::PanicInfo",
    "core::panic::PanicMessage",
    "core::time::DisplaySeconds",
    "core::num::can_not_overflow",
    "core::io::IoHandle",
    "core::fmt::NumBufferTrait",
    "core::ffi::c_str::Bytes",
    "alloc::intrinsics::write_box_via_move",
];

/// Which items of `core` and `alloc` are spelled `std::`.
pub(crate) struct StdSpelling {
    /// The loaded `core`.
    core: Option<CrateNum>,
    /// The loaded `alloc`.
    alloc: Option<CrateNum>,
}

impl StdSpelling {
    /// The spelling for the crates that `tcx` loads.
    pub(crate) fn new(tcx: TyCtxt<'_>) -> Self {
        let mut spelling = Self {
            core: None,
            alloc: None,
        };
        for &krate in tcx.crates(()) {
            match SysrootCrate::of(tcx, krate) {
                Some(SysrootCrate::Core) => spelling.core = Some(krate),
                Some(SysrootCrate::Alloc) => spelling.alloc = Some(krate),
                _ => {}
            }
        }
        spelling
    }

    /// Whether the item of `krate` whose own-crate path `path` is a visible public path (not
    /// hidden, not a definition path) is spelled `std::` and `path`.
    pub(crate) fn spells_std(&self, krate: CrateNum, path: &[Symbol]) -> bool {
        self.name_of(krate)
            .is_some_and(|name| exception(name, path).is_none())
    }

    /// `core` or `alloc` for those crates, else `None`.
    fn name_of(&self, krate: CrateNum) -> Option<Symbol> {
        if Some(krate) == self.core {
            Some(sym::core)
        } else if Some(krate) == self.alloc {
            Some(sym::alloc)
        } else {
            None
        }
    }
}

/// The index of the exception of [`STD_SPELLING_EXCEPTIONS`] that covers the item of the crate
/// `krate` with the path `path`, if any.
fn exception(krate: Symbol, path: &[Symbol]) -> Option<usize> {
    STD_SPELLING_EXCEPTIONS.iter().position(|exception| {
        let mut segments = exception.split("::");
        segments.next() == Some(krate.as_str()) && {
            let mut path = path.iter();
            segments.all(|segment| path.next().is_some_and(|name| name.as_str() == segment))
        }
    })
}

/// Verifies [`STD_SPELLING_EXCEPTIONS`] on the crates that `tcx` loads, which must include `std`:
/// every function, type, trait, constant and static of `core` and `alloc` with a visible public
/// path that no exception covers has that path in `std` (a public path to the same item), every
/// exception names an item and covers one that has not, and the depth-bounded lookup of each
/// public path finds the path of the whole walk.
pub(crate) fn check_std_spelling(tcx: TyCtxt<'_>) -> SelfCheck {
    let crates = CrateNames::new(tcx);
    let resolver = PathResolver::new(tcx, &crates, false);
    let spelling = StdSpelling::new(tcx);
    let walked = PublicPaths::new(tcx);
    let looked_up = PublicPaths::new(tcx);
    let mut check = SelfCheck {
        name: "std spelling".to_owned(),
        checked: 0,
        problems: Vec::new(),
    };
    let Some(&std) = crates.named(sym::std).first() else {
        check.problems.push("`std` is not loaded".to_owned());
        return check;
    };
    let mut needed = [false; STD_SPELLING_EXCEPTIONS.len()];
    for krate in [spelling.core, spelling.alloc].into_iter().flatten() {
        let label = crates.label(krate).unwrap_or_default();
        for (item, path) in walked.visible_items(krate) {
            if !is_checked(tcx.def_kind(item)) {
                continue;
            }
            check.checked += 1;
            let found = looked_up.path(item);
            if found.as_ref() != Some(&(path.clone(), false)) {
                check.problems.push(format!(
                    "`{label}::{}`: the lookup of its public path gives {found:?}",
                    joined(&path)
                ));
            }
            let respelled = names_publicly(tcx, std, &path, item);
            if spelling.spells_std(krate, &path) {
                if !respelled {
                    check.problems.push(format!(
                        "`{label}::{0}` is not `std::{0}`: `std` names another item or none",
                        joined(&path)
                    ));
                }
            } else if let Some(index) = spelling
                .name_of(krate)
                .and_then(|name| exception(name, &path))
            {
                needed[index] |= !respelled;
            }
        }
    }
    for (exception, needed) in STD_SPELLING_EXCEPTIONS.into_iter().zip(needed) {
        match resolver.resolve(exception) {
            // The rule matches public paths: an exception written as another path matches none.
            Resolved::Items(items)
                if !items.iter().any(|&item| {
                    walked.path(item).is_some_and(|(path, hidden)| {
                        !hidden
                            && exception.split_once("::").map(|(_, rest)| rest)
                                == Some(&joined(&path))
                    })
                }) =>
            {
                check.problems.push(format!(
                    "the exception `{exception}` is not the public path of an item"
                ));
            }
            Resolved::Items(_) if !needed => check.problems.push(format!(
                "the exception `{exception}` is not needed: `std::` names each of its items"
            )),
            Resolved::Items(_) => {}
            Resolved::Child { parents, name } => check.problems.push(format!(
                "the exception `{exception}` names no item: no `{name}` under {}",
                parents
                    .iter()
                    .map(|&parent| format!("`{}`", tcx.def_path_str(parent)))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            Resolved::Nothing => check
                .problems
                .push(format!("the exception `{exception}` names no item")),
        }
    }
    check.problems.sort_unstable();
    check
}

/// Whether the self-check covers an item of `kind`: the functions, types, traits, constants and
/// statics, the module children that a canonical path names (a module only starts paths).
fn is_checked(kind: DefKind) -> bool {
    matches!(
        kind,
        DefKind::Fn
            | DefKind::AssocFn
            | DefKind::Struct
            | DefKind::Enum
            | DefKind::Union
            | DefKind::Trait
            | DefKind::TraitAlias
            | DefKind::TyAlias
            | DefKind::ForeignTy
            | DefKind::Static { .. }
            | DefKind::Const
    )
}

/// Whether `std::` and `path` is a public path of `item`: each segment a public child of a
/// module, an enum or a trait, from the root of `std`.
fn names_publicly(tcx: TyCtxt<'_>, std: CrateNum, path: &[Symbol], item: DefId) -> bool {
    let mut scopes: SmallVec<[DefId; 2]> = SmallVec::new();
    scopes.push(std.as_def_id());
    for (index, &name) in path.iter().enumerate() {
        let last = index + 1 == path.len();
        let mut next = SmallVec::new();
        for &scope in &scopes {
            for child in tcx.module_children(scope) {
                if child.ident.name != name || !child.vis.is_public() {
                    continue;
                }
                let Res::Def(kind, def_id) = child.res else {
                    continue;
                };
                if last {
                    if def_id == item {
                        return true;
                    }
                } else if kind.is_module_like() && !next.contains(&def_id) {
                    next.push(def_id);
                }
            }
        }
        scopes = next;
    }
    false
}

/// The segments of `path` joined by `::`.
fn joined(path: &[Symbol]) -> String {
    let mut text = String::new();
    for (index, segment) in path.iter().enumerate() {
        if index > 0 {
            text.push_str("::");
        }
        text.push_str(segment.as_str());
    }
    text
}
