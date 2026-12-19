//! The names of functions and types in keys, witnesses and diagnostics.
//!
//! The compiler prints a path through the shortest visible re-export. A crate that declares
//! `extern crate alloc;` in a module (`block`) makes the standard library visible through that
//! module, so the compiler prints `block::alloc::vec::Vec::push`; [`Names`] prints
//! `alloc::vec::Vec::push` (kyle-elliott/heapguard#6). A dependency that re-exports a crate of the
//! sysroot (`pub extern crate alloc;`) makes it visible through that dependency, so the compiler
//! prints `dep::alloc::collections::btree::node::NodeRef`; [`Names`] prints
//! `alloc::collections::btree::node::NodeRef` (kyle-elliott/heapguard#40).
//!
//! The compiler prints a local closure by its span, which does not tell apart its instances in
//! the instances of a generic function; [`Names::instance_key`] names such a closure by its path
//! with the arguments of its parent (kyle-elliott/heapguard#38).
//!
//! The compiler prints the items of two crates of one name (two versions of a crate) by the same
//! paths; [`Names::instance_key`] adds the identity of their crates to the key, not to the name
//! (kyle-elliott/heapguard#66).

use crate::rustc_util::{SharedCrates, SysrootCrate, push_identity_hash, unprinted_identity};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{CRATE_DEF_ID, DefId};
use rustc_middle::ty::{GenericArgs, Instance, List, Ty, TyCtxt, TyKind};

/// The key of an instance in the call graph and its name.
#[derive(Debug)]
pub(crate) struct InstanceKey {
    /// The path of the instance with its generic arguments, then `#` and a hash of the
    /// arguments and crates whose identity the printed path leaves out, when it leaves out any:
    /// each instance has a key of its own. The path names such arguments by their paths
    /// ([`Names::instance_key`]). The key of a polymorphic instance that a caller walks knowing
    /// more of its type parameters to need no drop goes on with those
    /// ([`InstanceKey::push_drop_free`]), and that of a 1-CFA specialization with the suffix of
    /// the specialization.
    pub(crate) key: String,
    /// The length of the path at the start of `key`.
    name_len: usize,
}

impl InstanceKey {
    /// The path of the instance with its generic arguments: its name in witnesses.
    pub(crate) fn name(&self) -> &str {
        &self.key[..self.name_len]
    }

    /// Appends the type parameters `drop_free` that the caller knows to need no drop
    /// ([`caller_drop_free_params`]), when there are any: the walk of the body under those facts
    /// gets a node of its own.
    ///
    /// [`caller_drop_free_params`]: super::drops::caller_drop_free_params
    pub(crate) fn push_drop_free(&mut self, drop_free: &List<Ty<'_>>) {
        use std::fmt::Write;
        let Some((first, rest)) = drop_free.split_first() else {
            return;
        };
        let _ = write!(self.key, " [drop_free:{first}");
        for ty in rest {
            let _ = write!(self.key, ";{ty}");
        }
        self.key.push(']');
    }
}

/// The printer of the names of one crate.
pub(crate) struct Names<'tcx> {
    tcx: TyCtxt<'tcx>,
    /// Each `extern crate` of a module other than the crate root, and each crate of the sysroot
    /// that the compiler prints by another path than its name: the path that the compiler prints
    /// for it with a trailing `::` (`block::alloc::`, `dep::alloc::`), and the name of the crate
    /// with a trailing `::` (`alloc::`). The longest paths come first.
    aliases: Vec<(String, String)>,
    /// The crates whose items print like those of another crate of the same name.
    shared: SharedCrates,
}

impl<'tcx> Names<'tcx> {
    /// The printer of the local crate of `tcx`.
    pub(crate) fn new(tcx: TyCtxt<'tcx>) -> Self {
        let local = tcx
            .hir_crate_items(())
            .definitions()
            .filter(|&def_id| {
                tcx.def_kind(def_id) == DefKind::ExternCrate
                    && tcx.local_parent(def_id) != CRATE_DEF_ID
            })
            .filter_map(|def_id| {
                let krate = tcx.extern_mod_stmt_cnum(def_id)?;
                Some((
                    format!("{}::", tcx.def_path_str(def_id.to_def_id())),
                    format!("{}::", tcx.crate_name(krate)),
                ))
            });
        // The items of a sysroot crate that `std` does not re-export print through the path of
        // its crate root, which is a dependency's `pub extern crate` when one re-exports it.
        let sysroot = tcx.crates(()).iter().filter_map(|&krate| {
            let name = SysrootCrate::of(tcx, krate)?.name();
            let mut printed = tcx.def_path_str(krate.as_def_id());
            (printed != name.as_str()).then(|| {
                printed.push_str("::");
                (printed, format!("{name}::"))
            })
        });
        let mut aliases: Vec<(String, String)> = local.chain(sysroot).collect();
        aliases.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        aliases.dedup();
        Self {
            tcx,
            aliases,
            shared: SharedCrates::new(tcx),
        }
    }

    /// The crates whose items print like those of another crate of the same name.
    pub(crate) fn shared_crates(&self) -> &SharedCrates {
        &self.shared
    }

    /// The path of `def_id`.
    pub(crate) fn def_path(&self, def_id: DefId) -> String {
        self.unalias(self.tcx.def_path_str(def_id))
    }

    /// The path of `def_id` with its generic arguments.
    pub(crate) fn with_args(&self, def_id: DefId, args: GenericArgs<'tcx>) -> String {
        if args.is_empty() {
            self.def_path(def_id)
        } else {
            self.unalias(self.tcx.def_path_str_with_args(def_id, args))
        }
    }

    /// The key of an instance in the call graph: its path with its generic arguments, and a hash
    /// of the arguments and crates that the printed path does not tell apart. The path names each
    /// closure of those arguments by its own path ([`Names::name_by_path`]), so their instances
    /// differ by name too; two crates of one name differ by the hash alone.
    pub(crate) fn instance_key(&self, instance: Instance<'tcx>) -> InstanceKey {
        let mut key = self.with_args(instance.def_id(), instance.args);
        let hash = self.name_unprinted(&mut key, instance.def_id(), instance.args);
        let name_len = key.len();
        if let Some(hash) = hash {
            push_identity_hash(&mut key, hash);
        }
        InstanceKey { key, name_len }
    }

    /// Names by their paths ([`Names::name_by_path`]) the closure-like types of `args` that
    /// `name`, the printed path of `def_id` with `args`, does not tell apart, and returns their
    /// hash ([`unprinted_identity`]), if any.
    fn name_unprinted(
        &self,
        name: &mut String,
        def_id: DefId,
        args: GenericArgs<'tcx>,
    ) -> Option<u64> {
        let mut unprinted = Vec::new();
        let hash = unprinted_identity(
            self.tcx,
            &self.shared,
            name,
            def_id,
            args,
            Some(&mut unprinted),
        );
        self.name_by_path(name, &unprinted);
        hash
    }

    /// Names each closure-like type of `types` in `name`, which prints it by its span
    /// (`{closure@src/lib.rs:6:11: 6:18}`), by its path with the arguments of its parent instead
    /// (`{closure@parse::<u8>::{closure#0}}`), as the compiler prints a closure of another crate:
    /// the span is the same for every instance of the parent. The path names the closures of
    /// those arguments the same way, down to any depth. `types` come in the order of `name`; one
    /// that `name` does not print by its span (the body of an `async fn`, printed with its
    /// arguments) stays.
    fn name_by_path(&self, name: &mut String, types: &[Ty<'tcx>]) {
        let mut from = 0;
        for ty in types {
            let (TyKind::Closure(def_id, args)
            | TyKind::Coroutine(def_id, args)
            | TyKind::CoroutineClosure(def_id, args)
            | TyKind::CoroutineWitness(def_id, args)) = *ty.kind()
            else {
                continue;
            };
            let span = self
                .tcx
                .sess
                .source_map()
                .span_to_diagnostic_string(self.tcx.def_span(def_id));
            let printed = format!("@{span}}}");
            let Some(at) = name[from..].find(&printed) else {
                continue;
            };
            let start = from + at + 1;
            let mut path = self.with_args(def_id, args);
            self.name_unprinted(&mut path, def_id, args);
            name.replace_range(start..start + span.len(), &path);
            from = start + path.len();
        }
    }

    /// The name of a type in witnesses, without the global allocator argument.
    pub(crate) fn ty(&self, ty: Ty<'tcx>) -> String {
        strip_global_alloc_suffix(self.unalias(ty.to_string()))
    }

    /// The path of `def_id` as the models name it: a re-export of the standard library
    /// (`schemars::_private::alloc::..`) by the crate that defines it.
    pub(crate) fn model_path(&self, def_id: DefId) -> String {
        canonicalize_stdlib_reexport(self.tcx, def_id, self.def_path(def_id))
    }

    /// Replaces each module path of a local `extern crate` by the name of its crate.
    fn unalias(&self, mut name: String) -> String {
        for (alias, krate) in &self.aliases {
            if name.contains(alias.as_str()) {
                name = replace_path_prefix(&name, alias, krate);
            }
        }
        name
    }
}

/// `text` with `prefix` replaced by `replacement` wherever `prefix` starts a path: not after an
/// identifier character or `:`.
fn replace_path_prefix(text: &str, prefix: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut previous = None;
    while let Some(at) = rest.find(prefix) {
        let before = rest[..at].chars().next_back().or(previous);
        out.push_str(&rest[..at]);
        if before.is_some_and(|c: char| c.is_alphanumeric() || c == '_' || c == ':') {
            out.push_str(prefix);
        } else {
            out.push_str(replacement);
        }
        previous = prefix.chars().next_back();
        rest = &rest[at + prefix.len()..];
    }
    out.push_str(rest);
    out
}

/// `def_path` of a standard library or `proc_macro` item by its own crate (`alloc::..`), not by
/// a re-export.
fn canonicalize_stdlib_reexport(tcx: TyCtxt<'_>, def_id: DefId, def_path: String) -> String {
    match SysrootCrate::of(tcx, def_id.krate) {
        Some(krate) => canonicalize_stdlib_reexport_path(krate, def_path),
        None => def_path,
    }
}

/// `def_path` of an item of `krate` rooted at `krate`, or at the `std` facade that prints it.
fn canonicalize_stdlib_reexport_path(krate: SysrootCrate, def_path: String) -> String {
    let name = krate.name();
    let k = name.as_str();
    let (prefix_angle, rest) = match def_path.strip_prefix('<') {
        Some(inner) => (true, inner),
        None => (false, def_path.as_str()),
    };
    // Already rooted at its own crate (`alloc::...` or `<alloc::...`), or at the `std` facade
    // (`std::alloc::alloc` of `alloc::alloc::alloc`), whose paths the models name: its `alloc`
    // segment is a module of `std`, not a re-export of the crate.
    if rest
        .split_once("::")
        .is_some_and(|(root, _)| root == k || SysrootCrate::is_stdlib_name(root))
    {
        return def_path;
    }
    // Anonymous re-exports (`extern crate alloc as _;`) print `_::...` or `<_::...`.
    if let Some(after) = rest.strip_prefix("_::") {
        return if prefix_angle {
            format!("<{k}::{after}")
        } else {
            format!("{k}::{after}")
        };
    }
    // Strip a re-export prefix only within the leading path head (before any `<`, `>`, or ` `),
    // so `::alloc::` inside generic arguments or `as ...` trait clauses is never truncated.
    let head = &rest[..rest.find(['<', '>', ' ']).unwrap_or(rest.len())];
    if let Some((pos, _)) = head
        .match_indices(k)
        .find(|&(pos, _)| head[..pos].ends_with("::") && head[pos + k.len()..].starts_with("::"))
    {
        let stripped = &rest[pos..];
        return if prefix_angle {
            format!("<{stripped}")
        } else {
            stripped.to_owned()
        };
    }
    def_path
}

/// `s` without the `Global` allocator argument of `Vec`, `Box` and the other collections.
pub(super) fn strip_global_alloc_suffix(s: String) -> String {
    if s.contains(", alloc::alloc::Global") || s.contains(", std::alloc::Global") {
        s.replace(", alloc::alloc::Global", "")
            .replace(", std::alloc::Global", "")
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::{canonicalize_stdlib_reexport_path, replace_path_prefix};
    use crate::rustc_util::SysrootCrate;

    #[test]
    fn a_module_path_of_an_extern_crate_becomes_the_crate_name() {
        assert_eq!(
            replace_path_prefix(
                "<block::alloc::vec::Vec<block::alloc::string::String>>::push",
                "block::alloc::",
                "alloc::"
            ),
            "<alloc::vec::Vec<alloc::string::String>>::push"
        );
    }

    #[test]
    fn a_longer_path_that_ends_with_the_alias_keeps_its_name() {
        assert_eq!(
            replace_path_prefix("superblock::alloc::f", "block::alloc::", "alloc::"),
            "superblock::alloc::f"
        );
        assert_eq!(
            replace_path_prefix("outer::block::alloc::f", "block::alloc::", "alloc::"),
            "outer::block::alloc::f"
        );
    }

    #[test]
    fn canonicalize_stdlib_reexport_preserves_qualified_and_generic_paths() {
        for (name, krate, input, expected) in [
            (
                "already rooted qualified alloc::alloc::Global",
                SysrootCrate::Alloc,
                "<alloc::alloc::Global as core::alloc::Allocator>::allocate",
                "<alloc::alloc::Global as core::alloc::Allocator>::allocate",
            ),
            (
                "generic arg containing ::alloc::",
                SysrootCrate::Alloc,
                "<alloc::boxed::Box<T, alloc::alloc::Global> as core::clone::Clone>::clone",
                "<alloc::boxed::Box<T, alloc::alloc::Global> as core::clone::Clone>::clone",
            ),
            (
                "re-exported qualified Vec",
                SysrootCrate::Alloc,
                "<schemars::_private::alloc::vec::Vec<T>>::push",
                "<alloc::vec::Vec<T>>::push",
            ),
            (
                "anonymous re-export qualified Vec",
                SysrootCrate::Alloc,
                "<_::vec::Vec<T>>::push",
                "<alloc::vec::Vec<T>>::push",
            ),
            (
                "anonymous proc_macro re-export",
                SysrootCrate::ProcMacro,
                "_::TokenStream::new",
                "proc_macro::TokenStream::new",
            ),
            (
                "crate name sharing std prefix",
                SysrootCrate::Std,
                "std_foo::std::io::stdout",
                "std::io::stdout",
            ),
            (
                "alloc function through the std facade",
                SysrootCrate::Alloc,
                "std::alloc::alloc",
                "std::alloc::alloc",
            ),
            (
                "alloc trait method through the std facade",
                SysrootCrate::Alloc,
                "<std::alloc::Global as std::alloc::Allocator>::allocate_zeroed",
                "<std::alloc::Global as std::alloc::Allocator>::allocate_zeroed",
            ),
        ] {
            // The names of the sysroot crates are symbols of the compiler's interner.
            rustc_span::create_default_session_globals_then(|| {
                assert_eq!(
                    canonicalize_stdlib_reexport_path(krate, input.to_owned()),
                    expected,
                    "case `{name}`"
                );
            });
        }
    }
}
