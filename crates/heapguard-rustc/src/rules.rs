//! The paths that the rules of the user name (`--assume-alloc-free`, `--custom-allocator`), matched
//! against the canonical paths of callees ([`CanonicalPrinter`]).
//!
//! A rule is a path (`Iterator::collect`, `my_arena::arena_alloc`), which names every instance of
//! the functions whose paths end with it after a `::`, or a path with generic arguments
//! (`<std::str::Chars as std::iter::Iterator>::collect::<std::string::String>`), which names that
//! one instance. Both are written as the keys spell them, with any whitespace and lifetimes
//! ([`normalize_path_text`]). A path also names a foreign function by its link symbol
//! (`__rust_alloc`).
//!
//! The rules are bucketed by the name of the item that they end in, so a callee is matched only
//! against the rules of its own name, and its paths are printed only then. A function is named by
//! its canonical path, by its definition path when that differs (an item that its crate
//! re-exports elsewhere), for an item of the analyzed crate by its public path as other crates
//! name it (`tracing_core::Subscriber` in `tracing_core`, where it is
//! `tracing_core::subscriber::Subscriber`), and, as a method of a trait impl, by the path of the
//! trait method (`std::io::Read::read`) and by its self type (`std::fs::File::read`,
//! `&std::fs::File::read`).

use crate::identity::CanonicalPrinter;
use heapguard_analysis::{CrateMark, write_resolved_marks};
use heapguard_report::normalize_path_text;
use rustc_hash::FxHashMap;
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{DefId, LOCAL_CRATE};
use rustc_middle::ty::{Instance, TyCtxt, TyKind};
use rustc_span::Symbol;
use smallvec::SmallVec;

/// A path that a rule of the user names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RulePath {
    /// The path as the keys spell it, without whitespace.
    path: String,
    /// The path names one instance: it holds generic arguments.
    instance: bool,
    /// The name of the item that the path ends in.
    name: Symbol,
}

impl RulePath {
    /// The rule path of `text`.
    pub(crate) fn parse(text: &str) -> Self {
        let path = normalize_path_text(text);
        let instance = path.contains('<');
        let name = Symbol::intern(last_segment(&path));
        Self {
            path,
            instance,
            name,
        }
    }

    /// The name of the item that the path ends in.
    pub(crate) fn name(&self) -> Symbol {
        self.name
    }

    /// Whether the path names `callee`.
    pub(crate) fn matches(&self, callee: &mut CalleeNames<'_, '_>) -> bool {
        if self.instance {
            return callee.instance_path().is_some_and(|name| self.names(name));
        }
        (callee.link_symbol == Some(self.name) && !self.path.contains("::"))
            || callee.paths().iter().any(|name| self.names(name))
    }

    /// Whether the rule names `path`, a path without whitespace: it is the path of the rule, or
    /// ends with it after a `::`.
    fn names(&self, path: &str) -> bool {
        path_ends_with(path, &self.path)
    }
}

/// The rules of one kind, by the name of the item that each ends in.
#[derive(Debug, Default)]
pub(crate) struct RuleBuckets {
    /// The rules of each name, by their index.
    by_name: FxHashMap<Symbol, SmallVec<[usize; 2]>>,
}

impl RuleBuckets {
    /// Files the rule `index` that ends in the item `name`.
    pub(crate) fn insert(&mut self, name: Symbol, index: usize) {
        self.by_name.entry(name).or_default().push(index);
    }

    /// The rules that may name the item `def_id` or its link symbol `link_symbol`.
    pub(crate) fn of(
        &self,
        tcx: TyCtxt<'_>,
        def_id: DefId,
        link_symbol: Option<Symbol>,
    ) -> impl Iterator<Item = usize> {
        let item_name = if self.by_name.is_empty() {
            None
        } else {
            tcx.opt_item_name(def_id)
        };
        let by_item = item_name.and_then(|name| self.by_name.get(&name));
        let by_symbol = link_symbol
            .filter(|&symbol| Some(symbol) != item_name)
            .and_then(|symbol| self.by_name.get(&symbol));
        by_item
            .into_iter()
            .chain(by_symbol)
            .flat_map(|rules| rules.iter().copied())
    }

    /// No rule.
    pub(crate) fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }
}

/// A callee that rules match: an item, with its instance when the call names one.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RuleCallee<'tcx> {
    /// The item of the callee.
    pub(crate) def_id: DefId,
    /// The instance of the call, when known.
    pub(crate) instance: Option<Instance<'tcx>>,
    /// The link symbol of a foreign function (`#[link_name]`).
    pub(crate) link_symbol: Option<Symbol>,
}

/// The names of a callee that rules match, printed on first need, without whitespace.
pub(crate) struct CalleeNames<'a, 'tcx> {
    tcx: TyCtxt<'tcx>,
    printer: &'a CanonicalPrinter<'tcx>,
    callee: RuleCallee<'tcx>,
    /// The link symbol of the callee.
    link_symbol: Option<Symbol>,
    /// The path of the instance with its arguments.
    instance_path: Option<String>,
    /// The paths of the item without arguments.
    paths: Option<SmallVec<[String; 4]>>,
}

impl<'a, 'tcx> CalleeNames<'a, 'tcx> {
    /// The names of `callee`, which `printer` prints.
    pub(crate) fn new(
        tcx: TyCtxt<'tcx>,
        printer: &'a CanonicalPrinter<'tcx>,
        callee: RuleCallee<'tcx>,
    ) -> Self {
        Self {
            tcx,
            printer,
            callee,
            link_symbol: callee.link_symbol,
            instance_path: None,
            paths: None,
        }
    }

    /// The canonical path of the instance with its arguments, when the call names one.
    fn instance_path(&mut self) -> Option<&str> {
        let instance = self.callee.instance?;
        let printer = self.printer;
        Some(self.instance_path.get_or_insert_with(|| {
            let mut path = String::new();
            printer.write_instance(instance.def_id(), instance.args, &mut path);
            without_whitespace(path)
        }))
    }

    /// The paths of the item without arguments: its canonical path, its definition path when that
    /// differs, for an item of the analyzed crate its public path when that differs, and for a
    /// method of a trait impl the path of the trait method and the paths by the self type. A path
    /// of an item of the analyzed crate starts with the name of the crate, so that a rule may name
    /// it as the other crates do (`two::arena_alloc`).
    pub(crate) fn paths(&mut self) -> &[String] {
        let (tcx, printer, def_id) = (self.tcx, self.printer, self.callee.def_id);
        self.paths.get_or_insert_with(|| {
            // The path that `write` prints of `item`.
            let print = |item: DefId, write: &dyn Fn(&mut String)| {
                let mut path = String::new();
                if item.is_local() {
                    path.push_str(tcx.crate_name(LOCAL_CRATE).as_str());
                    path.push_str("::");
                }
                let from = path.len();
                write(&mut path);
                if path[from..].starts_with('<') {
                    path.replace_range(..from, "");
                }
                without_generic_args(&without_whitespace(path))
            };
            let mut paths: SmallVec<[String; 4]> = SmallVec::new();
            paths.push(print(def_id, &|out| printer.write_item(def_id, out)));
            let definition = print(def_id, &|out| printer.write_definition_path(def_id, out));
            if definition != paths[0] {
                paths.push(definition);
            }
            if def_id.is_local() {
                let public = public_path(printer, def_id);
                if !paths.contains(&public) {
                    paths.push(public);
                }
            }
            if let Some(trait_method) = tcx.trait_item_of(def_id) {
                paths.push(print(trait_method, &|out| {
                    printer.write_item(trait_method, out);
                }));
                let impl_id = tcx.parent(def_id);
                if matches!(tcx.def_kind(impl_id), DefKind::Impl { of_trait: true }) {
                    let self_ty = tcx
                        .impl_trait_ref(impl_id)
                        .instantiate_identity()
                        .skip_normalization()
                        .self_ty();
                    let (prefix, adt) = match *self_ty.kind() {
                        TyKind::Adt(adt, _) => ("", Some(adt.did())),
                        TyKind::Ref(_, inner, _) => match *inner.kind() {
                            TyKind::Adt(adt, _) => ("&", Some(adt.did())),
                            _ => ("", None),
                        },
                        _ => ("", None),
                    };
                    if let Some(adt) = adt {
                        let method = tcx.item_name(def_id);
                        let by_self_type = print(adt, &|out| {
                            printer.write_item(adt, out);
                            out.push_str("::");
                            out.push_str(method.as_str());
                        });
                        paths.push(format!("{prefix}{by_self_type}"));
                    }
                }
            }
            paths
        })
    }
}

/// The path of `def_id`, an item of the analyzed crate, as other crates name it: its public path
/// after the name of the crate, without whitespace and generic arguments.
fn public_path(printer: &CanonicalPrinter<'_>, def_id: DefId) -> String {
    let marked = printer.exporting(|| {
        let mut out = String::new();
        printer.write_item(def_id, &mut out);
        out
    });
    let mut path = String::with_capacity(marked.len());
    write_resolved_marks(&marked, &mut path, |crate_mark, out| {
        out.push_str(match crate_mark {
            CrateMark::Std => "std",
            CrateMark::Crate { name, .. } => name,
        });
        true
    });
    without_generic_args(&without_whitespace(path))
}

/// Whether `name` is `suffix` or ends with `::suffix`.
pub(crate) fn path_ends_with(name: &str, suffix: &str) -> bool {
    name == suffix
        || name
            .strip_suffix(suffix)
            .is_some_and(|rest| rest.ends_with("::"))
}

/// The name of the item that `path` ends in: its last segment outside of angle brackets
/// (`collect` of `<Chars as Iterator>::collect::<String>`).
fn last_segment(path: &str) -> &str {
    let bytes = path.as_bytes();
    let mut depth = 0usize;
    let mut start = 0;
    let mut end = path.len();
    for (index, &byte) in bytes.iter().enumerate() {
        match byte {
            b'<' => {
                if depth == 0 && index > start && end == path.len() {
                    end = index;
                }
                depth += 1;
            }
            b'>' if index == 0 || bytes[index - 1] != b'-' => depth = depth.saturating_sub(1),
            // A `::` that a `<` follows opens the arguments of the segment before it.
            b':' if depth == 0
                && bytes.get(index + 1) == Some(&b':')
                && bytes.get(index + 2).is_some_and(|&next| next != b'<') =>
            {
                start = index + 2;
                end = path.len();
            }
            _ => {}
        }
    }
    let end = if bytes.get(end.wrapping_sub(2)..end) == Some(b"::") {
        end - 2
    } else {
        end
    };
    &path[start..end.max(start)]
}

/// `text` without whitespace.
fn without_whitespace(text: String) -> String {
    if text.contains(char::is_whitespace) {
        text.chars().filter(|c| !c.is_whitespace()).collect()
    } else {
        text
    }
}

/// `path` without the generic arguments of its segments (`std::vec::Vec::<T>::push` as
/// `std::vec::Vec::push`); a qualified self type (`<File as Read>::read`) stays.
fn without_generic_args(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(start) = rest.find("::<") {
        out.push_str(&rest[..start]);
        let bytes = rest.as_bytes();
        let mut depth = 0usize;
        let mut end = rest.len();
        for (index, &byte) in bytes.iter().enumerate().skip(start + 2) {
            match byte {
                b'<' => depth += 1,
                b'>' if bytes[index - 1] != b'-' => {
                    depth -= 1;
                    if depth == 0 {
                        end = index + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::{RulePath, last_segment, path_ends_with, without_generic_args};

    #[test]
    fn a_rule_names_paths_as_the_keys_spell_them() {
        rustc_span::create_default_session_globals_then(|| {
            let instance = RulePath::parse(
                "<std::slice::Iter<'_, u8> as std::iter::Iterator>::collect::<std::vec::Vec<u8>>",
            );
            assert!(instance.instance);
            assert_eq!(instance.name().as_str(), "collect");
            assert!(instance.names(
                "<std::slice::Iter<u8>asstd::iter::Iterator>::collect::<std::vec::Vec<u8>>"
            ));
            assert!(
                !instance.names(
                    "<std::str::Charsasstd::iter::Iterator>::collect::<std::string::String>"
                )
            );
            let item = RulePath::parse("core::iter::Iterator::collect");
            assert!(!item.instance);
            assert!(item.names("std::iter::Iterator::collect"));
            assert!(!RulePath::parse("terator::collect").names("std::iter::Iterator::collect"));
        });
    }

    #[test]
    fn a_rule_ends_in_the_name_of_its_item() {
        for (path, name) in [
            ("Iterator::collect", "collect"),
            (
                "<std::str::Charsasstd::iter::Iterator>::collect::<std::string::String>",
                "collect",
            ),
            ("<[u64]>::sort", "sort"),
            ("__rust_alloc", "__rust_alloc"),
            ("std::vec::Vec::<u8>::push", "push"),
        ] {
            assert_eq!(last_segment(path), name, "{path}");
        }
    }

    #[test]
    fn a_path_ends_with_whole_segments() {
        assert!(path_ends_with(
            "std::iter::Iterator::collect",
            "Iterator::collect"
        ));
        assert!(!path_ends_with(
            "std::iter::Iterator::collect",
            "terator::collect"
        ));
        assert_eq!(
            without_generic_args("std::vec::Vec::<T>::push::<fn(u8)->u8>"),
            "std::vec::Vec::push"
        );
    }
}
