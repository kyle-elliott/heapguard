//! The paths of the items of the sysroot crates as those crates print them, whatever else the
//! analyzed crate sees.
//!
//! The compiler prints an item of another crate by its shortest public path from the roots of the
//! crates that the analyzed crate names (`visible_parent_map`). A dependency's re-export of an item
//! of `std` (`pub use std::sync::Condvar;`) is shorter than the path in `std`, so the compiler
//! prints `dep::Condvar::notify_one` in every crate that sees the dependency, also where the code
//! names `std::sync::Condvar` (kyle-elliott/heapguard#67). A `no_std` crate that reaches `std` only
//! through a dependency names no root of `std`, so the compiler prints the items of `std` by the
//! modules that define them (`std::io::stdio::_eprint`, not `std::io::_eprint`).
//!
//! [`sysroot_aliases`] walks the public modules of the sysroot crates alone, as the compiler walks
//! those of all crates, and gives each item that the compiler prints by another path the path of
//! that walk: the path that a crate that names only `std` prints, which the models name, whatever
//! else the analyzed crate sees.

use crate::rustc_util::SysrootCrate;
use rustc_hash::FxHashMap;
use rustc_hir::def::DefKind;
use rustc_hir::def_id::DefId;
use rustc_hir::definitions::DefPathData;
use rustc_middle::ty::TyCtxt;
use rustc_span::{Symbol, kw};
use std::collections::VecDeque;
use std::collections::hash_map::Entry;

/// The sysroot crates whose roots start the walk where the analyzed crate loads `std`, in the
/// order in which their roots start it: of two paths of the same length, that from the earlier
/// root names the item. A crate with `std` names no other crate of the standard library: an item
/// of `core` or `alloc` has its path in `std`, or else the path of the module that defines it,
/// also in a `no_std` crate that loads `std` through a dependency.
const STD_ROOTS: [SysrootCrate; 2] = [SysrootCrate::Std, SysrootCrate::ProcMacro];

/// The sysroot crates whose roots start the walk where the analyzed crate does not load `std`, in
/// the order of [`STD_ROOTS`]: those that a `no_std` crate names.
const NO_STD_ROOTS: [SysrootCrate; 3] = [
    SysrootCrate::Core,
    SysrootCrate::Alloc,
    SysrootCrate::ProcMacro,
];

/// Each path that the compiler prints for an item of a sysroot crate where the walk of the public
/// modules of the sysroot crates alone names the item by another path, with that path:
/// `reexp::Condvar` and `std::sync::Condvar`. The paths have no generic arguments.
pub(super) fn sysroot_aliases(tcx: TyCtxt<'_>) -> Vec<(String, String)> {
    let parents = sysroot_parents(tcx);
    let printed = tcx.visible_parent_map(());
    let mut aliases = Vec::new();
    for (&item, &parent) in &parents {
        // The compiler takes the same step from `item`: an alias of an ancestor, if any, covers
        // the path.
        let same_step = match printed.get(&item) {
            Some(&printed_parent) => printed_parent == parent,
            None => tcx.opt_parent(item) == Some(parent),
        };
        // A macro is not in the paths of functions and types; a constructor prints as its
        // struct or variant.
        if same_step || matches!(tcx.def_kind(item), DefKind::Macro(_) | DefKind::Ctor(..)) {
            continue;
        }
        let from = tcx.def_path_str(item);
        let to = sysroot_path(tcx, &parents, item);
        if from != to {
            aliases.push((from, to));
        }
    }
    aliases
}

/// Each item that the public modules of the sysroot crates reach, with the module, enum or trait
/// that names it on its shortest path from their roots ([`STD_ROOTS`], [`NO_STD_ROOTS`]). The walk
/// is that of `visible_parent_map` in the compiler over the sysroot crates alone: an item that
/// only a `_` re-export or a `#[doc(hidden)]` module or re-export names takes that parent last.
fn sysroot_parents(tcx: TyCtxt<'_>) -> FxHashMap<DefId, DefId> {
    let loaded: Vec<(SysrootCrate, DefId)> = tcx
        .crates(())
        .iter()
        .filter_map(|&krate| Some((SysrootCrate::of(tcx, krate)?, krate.as_def_id())))
        .collect();
    let roots: &[SysrootCrate] = if loaded
        .iter()
        .any(|&(sysroot, _)| sysroot == SysrootCrate::Std)
    {
        &STD_ROOTS
    } else {
        &NO_STD_ROOTS
    };
    let mut queue: VecDeque<DefId> = roots
        .iter()
        .filter_map(|&root| {
            let &(_, root) = loaded.iter().find(|&&(sysroot, _)| sysroot == root)?;
            Some(root)
        })
        .collect();
    let mut parents = FxHashMap::default();
    let mut fallback: FxHashMap<DefId, DefId> = FxHashMap::default();
    while let Some(module) = queue.pop_front() {
        let hidden_module = tcx.is_doc_hidden(module);
        for child in tcx.module_children(module) {
            if !child.vis.is_public() {
                continue;
            }
            let Some(def_id) = child.res.opt_def_id() else {
                continue;
            };
            let hidden = hidden_module
                || child.ident.name == kw::Underscore
                || child
                    .reexport_chain
                    .first()
                    .and_then(|reexport| reexport.id())
                    .is_some_and(|id| tcx.is_doc_hidden(id));
            let Entry::Vacant(entry) = parents.entry(def_id) else {
                continue;
            };
            if !hidden {
                entry.insert(module);
            }
            if fallback.contains_key(&def_id) {
                continue;
            }
            if hidden {
                fallback.insert(def_id, module);
            }
            if child.res.module_like_def_id().is_some() {
                queue.push_back(def_id);
            }
        }
    }
    for (item, parent) in fallback {
        parents.entry(item).or_insert(parent);
    }
    parents
}

/// The path of `item` from the roots of the sysroot crates ([`sysroot_parents`]), or, where that
/// path does not print, the path of the module that defines it and its name, as the compiler
/// prints an item.
fn sysroot_path(tcx: TyCtxt<'_>, parents: &FxHashMap<DefId, DefId>, item: DefId) -> String {
    let mut names = Vec::new();
    let mut path = if let Some(root) = visible_names(tcx, parents, item, &mut names) {
        root.to_string()
    } else {
        names.clear();
        names.push(tcx.item_name(item));
        sysroot_path(tcx, parents, tcx.parent(item))
    };
    for name in names.iter().rev() {
        path.push_str("::");
        path.push_str(name.as_str());
    }
    path
}

/// Pushes the names of the path of `item` from the roots of the sysroot crates to `names`, the
/// last first, and returns the name of its crate. Each step goes as the compiler takes it: a type,
/// module or trait by the name of its re-export, another item by its own name. `None` where the
/// path does not print: an item without a parent, a parent that names it only `_`, or a cycle.
fn visible_names(
    tcx: TyCtxt<'_>,
    parents: &FxHashMap<DefId, DefId>,
    item: DefId,
    names: &mut Vec<Symbol>,
) -> Option<Symbol> {
    let mut passed: Vec<DefId> = Vec::new();
    let mut current = item;
    while !current.is_crate_root() {
        let parent = *parents.get(&current)?;
        if passed.contains(&parent) {
            return None;
        }
        let name = match tcx.def_key(current).disambiguated_data.data {
            DefPathData::TypeNs(_) if tcx.opt_parent(current) != Some(parent) => {
                tcx.module_children(parent)
                    .iter()
                    .filter(|child| child.res.opt_def_id() == Some(current))
                    .find(|child| child.vis.is_public() && child.ident.name != kw::Underscore)?
                    .ident
                    .name
            }
            _ => tcx.item_name(current),
        };
        names.push(name);
        passed.push(parent);
        current = parent;
    }
    Some(tcx.crate_name(current.krate))
}
