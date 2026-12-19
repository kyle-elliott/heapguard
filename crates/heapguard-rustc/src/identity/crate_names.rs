//! The label that starts the canonical path of an item of a loaded crate: the crate's name, told
//! apart from another loaded crate of the same name by the end of its root file (`foo@foo1`) or,
//! for a dependency of the standard library that the analyzed crate cannot name, by `@std`
//! (`hashbrown@std`), and from an item at the root of the analyzed crate by a leading `::`
//! (`::dep`).

use heapguard_analysis::CrateMark;
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::ItemKind;
use rustc_hir::def_id::{CrateNum, LOCAL_CRATE};
use rustc_middle::ty::TyCtxt;
use rustc_span::{FileName, RemapPathScopeComponents, Symbol, sym};
use smallvec::SmallVec;
use std::path::{Component, Path, PathBuf};

/// The crates of the standard library. A crate that the analyzed crate reaches only through them
/// is one of their own dependencies (`hashbrown`, `libc`, `gimli` of `std`), which no path of the
/// analyzed crate names.
const STANDARD_LIBRARY: [Symbol; 5] = [sym::std, sym::core, sym::alloc, sym::proc_macro, sym::test];

/// The label of each loaded crate, and the loaded crates of each name.
pub(crate) struct CrateNames {
    /// The label of each loaded crate other than the local one.
    labels: FxHashMap<CrateNum, Box<str>>,
    /// The loaded crates of each name, the local one excluded.
    by_name: FxHashMap<Symbol, SmallVec<[CrateNum; 2]>>,
    /// Each crate, the local one included, by its stable crate id, which the marks of the
    /// summaries of other crates name it by.
    by_stable_id: FxHashMap<u64, CrateNum>,
    /// The label of the items of `std`, and of those of `core` and `alloc` that print as `std::`,
    /// whether or not `std` is loaded: `std`, or `::std` beside a root item named `std`.
    std_label: &'static str,
}

impl CrateNames {
    /// The labels of the crates that `tcx` loads.
    pub(crate) fn new(tcx: TyCtxt<'_>) -> Self {
        let mut by_name: FxHashMap<Symbol, SmallVec<[CrateNum; 2]>> = FxHashMap::default();
        let mut by_stable_id = FxHashMap::default();
        by_stable_id.insert(tcx.stable_crate_id(LOCAL_CRATE).as_u64(), LOCAL_CRATE);
        for &krate in tcx.crates(()) {
            by_name
                .entry(tcx.crate_name(krate))
                .or_default()
                .push(krate);
            by_stable_id.insert(tcx.stable_crate_id(krate).as_u64(), krate);
        }
        let shadowed = root_item_names(tcx);
        let mut labels = FxHashMap::default();
        for (&name, crates) in &by_name {
            let lead = if shadowed.contains(&name) { "::" } else { "" };
            let start = format!("{lead}{name}");
            if let [krate] = crates[..] {
                labels.insert(krate, start.into_boxed_str());
                continue;
            }
            let (internal, own): (SmallVec<[CrateNum; 2]>, SmallVec<[CrateNum; 2]>) = crates
                .iter()
                .copied()
                .partition(|&krate| only_through_standard_library(tcx, krate));
            insert_labels(tcx, &mut labels, &start, &own, false);
            insert_labels(tcx, &mut labels, &start, &internal, true);
        }
        let std_label = if shadowed.contains(&sym::std) {
            "::std"
        } else {
            "std"
        };
        Self {
            labels,
            by_name,
            by_stable_id,
            std_label,
        }
    }

    /// Appends the label of the crate of `crate_mark` in a frame of the summary of another crate:
    /// the label of that crate here, its name for a crate that this crate does not load; false
    /// for the local crate, whose paths start without one.
    pub(crate) fn write_mark_label(&self, crate_mark: CrateMark<'_>, out: &mut String) -> bool {
        match crate_mark {
            CrateMark::Std => out.push_str(self.std_label),
            CrateMark::Crate { id, name } => match self.by_stable_id.get(&id) {
                Some(&krate) => match self.label(krate) {
                    Some(label) => out.push_str(label),
                    None => return false,
                },
                None => out.push_str(name),
            },
        }
        true
    }

    /// The label of the items of `std` and of the items of `core` and `alloc` that print as
    /// `std::`: `std`, or `::std` beside a root item named `std`.
    pub(crate) fn std_label(&self) -> &'static str {
        self.std_label
    }

    /// The label of `krate`: `name`, `name@dis`, `::name` or `::name@dis` (`dis` is `std` or
    /// starts with `std/` for a dependency of the standard library); `None` for the local crate,
    /// whose paths start without one.
    pub(crate) fn label(&self, krate: CrateNum) -> Option<&str> {
        self.labels.get(&krate).map(AsRef::as_ref)
    }

    /// The loaded crates named `name`, the local one excluded.
    pub(crate) fn named(&self, name: Symbol) -> &[CrateNum] {
        self.by_name.get(&name).map_or(&[], |crates| &crates[..])
    }

    /// The loaded crate, the local one included, with the stable crate id `id`; none for a
    /// crate that this crate does not load.
    pub(crate) fn by_stable_id(&self, id: u64) -> Option<CrateNum> {
        self.by_stable_id.get(&id).copied()
    }
}

/// Inserts into `labels` the label of each crate of `crates`, which share their name with another
/// loaded crate and start their labels with `start` (`name` or `::name`). The dependencies of the
/// standard library (`internal`) are `start@std`, or `start@std/dis` where several; the others
/// `start` where one, else `start@dis` (`foo@foo1`), whatever copies of the standard library
/// share their name. `dis` tells the crates of `crates` alone apart, by the ends of their root
/// files ([`distinguisher`]), else by their stable crate ids.
fn insert_labels(
    tcx: TyCtxt<'_>,
    labels: &mut FxHashMap<CrateNum, Box<str>>,
    start: &str,
    crates: &[CrateNum],
    internal: bool,
) {
    let mark = if internal { "@std" } else { "" };
    if let [krate] = *crates {
        labels.insert(krate, format!("{start}{mark}").into_boxed_str());
        return;
    }
    let separator = if internal { '/' } else { '@' };
    let roots: Vec<PathBuf> = crates.iter().map(|&krate| root_file(tcx, krate)).collect();
    let shared = shared_end(&roots);
    for (index, (&krate, root)) in crates.iter().zip(&roots).enumerate() {
        let others = roots
            .iter()
            .enumerate()
            .filter(|&(other, _)| other != index)
            .map(|(_, other)| other.as_path());
        let distinct = distinguisher(root, others, shared)
            .unwrap_or_else(|| format!("{:016x}", tcx.stable_crate_id(krate).as_u64()));
        labels.insert(
            krate,
            format!("{start}{mark}{separator}{distinct}").into_boxed_str(),
        );
    }
}

/// Whether the analyzed crate reaches `krate` only through a crate of [`STANDARD_LIBRARY`]. For
/// each loaded crate rustc keeps one chain of dependents up to a crate that the analyzed crate
/// names (`extern_crate`), a crate it names itself before any other: `krate` is a dependency of
/// the standard library when that chain passes through one of its crates. The chain of a crate
/// that the analyzed crate or one of its dependencies names never does, as the standard library
/// depends on none of their crates. A crate without a chain, which the compiler injects, counts
/// as reached otherwise.
fn only_through_standard_library(tcx: TyCtxt<'_>, krate: CrateNum) -> bool {
    let mut current = krate;
    while let Some(extern_crate) = tcx.extern_crate(current)
        && !extern_crate.is_direct()
    {
        current = extern_crate.dependency_of;
        if STANDARD_LIBRARY.contains(&tcx.crate_name(current)) {
            return true;
        }
    }
    false
}

/// The names of the items at the root of the local crate, which start the paths of its items: a
/// `use`, a macro and an `extern crate` start none, and a foreign item counts without its block.
fn root_item_names(tcx: TyCtxt<'_>) -> FxHashSet<Symbol> {
    let mut names = FxHashSet::default();
    for &id in tcx.hir_root_module().item_ids {
        let item = tcx.hir_item(id);
        match item.kind {
            ItemKind::Use(..) | ItemKind::Macro(..) | ItemKind::ExternCrate(..) => {}
            ItemKind::ForeignMod { items, .. } => names.extend(
                items
                    .iter()
                    .map(|&foreign| tcx.hir_foreign_item(foreign).ident.name),
            ),
            ref kind => names.extend(kind.ident().map(|ident| ident.name)),
        }
    }
    names
}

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

/// How many components at the end of every path of `roots` are the same (`src/lib.rs`).
fn shared_end(roots: &[PathBuf]) -> usize {
    let Some((first, others)) = roots.split_first() else {
        return 0;
    };
    others
        .iter()
        .fold(first.components().count(), |shared, other| {
            first
                .components()
                .rev()
                .zip(other.components().rev())
                .take(shared)
                .take_while(|(a, b)| a == b)
                .count()
        })
}

/// The text after `@` in the label of the crate with the root file `root` among the crates of its
/// name with the root files `others`: the components of `root` that tell it apart
/// ([`distinct_end`]) without the last `shared` ones, which all of them have, joined by `/`
/// (`foo1`, `hashbrown-0.14.5`, `vendor/hashbrown-0.15.2`). At least one component stays. `None`
/// when another crate has the same root file.
fn distinguisher<'a>(
    root: &Path,
    others: impl Iterator<Item = &'a Path>,
    shared: usize,
) -> Option<String> {
    let end = distinct_end(root, others)?;
    let components: Vec<Component<'_>> = root.components().collect();
    let kept = &components[components.len() - end..components.len() - shared.min(end - 1)];
    let mut text = String::new();
    for component in kept {
        let Component::Normal(name) = component else {
            continue;
        };
        if !text.is_empty() {
            text.push('/');
        }
        text.push_str(&name.to_string_lossy());
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::{distinguisher, shared_end};
    use std::path::{Path, PathBuf};

    #[test]
    fn a_label_tells_the_crates_of_one_name_apart() {
        const REGISTRY: &str = "/home/a/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f";
        for (name, roots, expected) in [
            (
                "two versions of crates.io: the directory of the package",
                vec![
                    format!("{REGISTRY}/foo-1.0.0/src/lib.rs"),
                    format!("{REGISTRY}/foo-2.0.0/src/lib.rs"),
                ],
                vec![Some("foo-1.0.0"), Some("foo-2.0.0")],
            ),
            (
                "one version vendored and on crates.io, and another version",
                vec![
                    "/w/vendor/hashbrown-0.15.2/src/lib.rs".to_owned(),
                    format!("{REGISTRY}/hashbrown-0.15.2/src/lib.rs"),
                    format!("{REGISTRY}/hashbrown-0.14.5/src/lib.rs"),
                ],
                vec![
                    Some("vendor/hashbrown-0.15.2"),
                    Some("index.crates.io-1949cf8c6b5b557f/hashbrown-0.15.2"),
                    Some("hashbrown-0.14.5"),
                ],
            ),
            (
                "the most that another crate shares, without what all share",
                vec![
                    "/w/a/foo/src/lib.rs".to_owned(),
                    "/w/b/foo/src/lib.rs".to_owned(),
                    "/w/foo2/src/lib.rs".to_owned(),
                ],
                vec![Some("a/foo"), Some("b/foo"), Some("foo2")],
            ),
            (
                "a root file at the end of another's: one component stays",
                vec!["foo/src/lib.rs".to_owned(), "/w/foo/src/lib.rs".to_owned()],
                vec![Some("foo"), Some("w")],
            ),
            (
                "the root file of another crate: none",
                vec![
                    "/w/foo/src/lib.rs".to_owned(),
                    "/w/foo/src/lib.rs".to_owned(),
                ],
                vec![None, None],
            ),
        ] {
            let roots: Vec<PathBuf> = roots.into_iter().map(PathBuf::from).collect();
            let shared = shared_end(&roots);
            let labels: Vec<Option<String>> = roots
                .iter()
                .enumerate()
                .map(|(index, root)| {
                    let others = roots
                        .iter()
                        .enumerate()
                        .filter(|&(other, _)| other != index)
                        .map(|(_, other)| Path::new(other));
                    distinguisher(root, others, shared)
                })
                .collect();
            let expected: Vec<Option<String>> = expected
                .into_iter()
                .map(|label| label.map(str::to_owned))
                .collect();
            assert_eq!(labels, expected, "case `{name}`");
        }
    }
}
