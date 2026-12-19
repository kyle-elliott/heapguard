//! The names of functions and types in keys, witnesses and diagnostics.
//!
//! The compiler prints a path through the shortest visible re-export. A crate that declares
//! `extern crate alloc;` in a module (`block`) makes the standard library visible through that
//! module, so the compiler prints `block::alloc::vec::Vec::push`; [`Names`] prints
//! `alloc::vec::Vec::push` (kyle-elliott/heapguard#6). A dependency that re-exports a crate of the
//! sysroot (`pub extern crate alloc;`) makes it visible through that dependency, so the compiler
//! prints `dep::alloc::collections::btree::node::NodeRef`; [`Names`] prints
//! `alloc::collections::btree::node::NodeRef` (kyle-elliott/heapguard#40). A dependency that
//! re-exports an item of the sysroot (`pub use std::sync::Condvar;`) makes the compiler print it
//! through that dependency (`dep::Condvar::notify_one`); [`Names`] prints each item of the sysroot
//! crates by its path in those crates ([`sysroot_aliases`]), `std::sync::Condvar::notify_one`
//! (kyle-elliott/heapguard#67). The models read these paths, so they apply wherever the analyzed
//! crate sees the item.
//!
//! The compiler prints a local closure by its span, which does not tell apart its instances in
//! the instances of a generic function; [`Names::instance_key`] names such a closure by its path
//! with the arguments of its parent (kyle-elliott/heapguard#38).
//!
//! The compiler prints the items of two crates of one name (two versions of a crate) by the same
//! paths, and those of a local module by the same paths as the crate of its name;
//! [`Names::instance_key`] adds the identity of their crates to the key, not to the name
//! (kyle-elliott/heapguard#66, kyle-elliott/heapguard#73). A key holds nothing that a build of
//! HeapGuard or the `-C metadata` of a crate changes (kyle-elliott/heapguard#71).

mod sysroot;

use crate::rustc_util::{
    SharedCrates, SysrootCrate, push_identity_hash, unprinted_identity, unprinted_ty_identity,
};
use rustc_hash::{FxHashMap, FxHasher};
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{CRATE_DEF_ID, DefId};
use rustc_middle::ty::{GenericArgs, Instance, List, Ty, TyCtxt, TyKind};
use std::hash::{Hash, Hasher};
use sysroot::sysroot_aliases;

/// The key of an instance in the call graph and its name.
#[derive(Debug)]
pub(crate) struct InstanceKey {
    /// The path of the instance with its generic arguments, then `#` and a hash of the crates
    /// whose identity the printed path leaves out, when it leaves out any: each instance has a
    /// key of its own. The path names the closures of its arguments by their paths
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
    /// Each path that the compiler prints where [`Names`] prints another, with that other path:
    /// an `extern crate` of a module other than the crate root and a crate of the sysroot that the
    /// compiler prints by another path than its name (`block::alloc`, `dep::alloc`) with the name
    /// of the crate (`alloc`), and an item of a sysroot crate that the compiler prints by another
    /// path than its path in the sysroot crates with that path ([`sysroot_aliases`]). A path that
    /// the compiler prints for two of them is none of them.
    aliases: FxHashMap<String, String>,
    /// The first segment of each path of `aliases`: a path that starts with another has none.
    alias_heads: Vec<String>,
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
                    tcx.def_path_str(def_id.to_def_id()),
                    tcx.crate_name(krate).to_string(),
                ))
            });
        // The items of a sysroot crate that `std` does not re-export print through the path of
        // its crate root, which is a dependency's `pub extern crate` when one re-exports it.
        let roots = tcx.crates(()).iter().filter_map(|&krate| {
            let name = SysrootCrate::of(tcx, krate)?.name();
            let printed = tcx.def_path_str(krate.as_def_id());
            (printed != name.as_str()).then(|| (printed, name.to_string()))
        });
        let mut pairs: Vec<(String, String)> =
            local.chain(roots).chain(sysroot_aliases(tcx)).collect();
        pairs.sort_unstable();
        pairs.dedup();
        let mut aliases = FxHashMap::default();
        let mut alias_heads: Vec<String> = Vec::new();
        let mut pairs = pairs.into_iter().peekable();
        while let Some((path, replacement)) = pairs.next() {
            // The compiler prints this path for two crates or items (`_` for two
            // `extern crate .. as _;`): it names neither.
            if pairs.next_if(|(next, _)| *next == path).is_some() {
                while pairs.next_if(|(next, _)| *next == path).is_some() {}
                continue;
            }
            let head = path.split("::").next().unwrap_or(&path);
            if !alias_heads.iter().any(|known| known == head) {
                alias_heads.push(head.to_owned());
            }
            aliases.insert(path, replacement);
        }
        Self {
            tcx,
            aliases,
            alias_heads,
            shared: SharedCrates::new(tcx),
        }
    }

    /// The path of `def_id`, which the models read: an item of a sysroot crate by its path in
    /// those crates, whatever re-exports the crate sees.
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
    /// of the crates that the printed path does not tell apart. The path names each closure of
    /// those arguments by its own path ([`Names::name_by_path`]), so their instances differ by
    /// name; two crates whose items print alike differ by the hash alone.
    pub(crate) fn instance_key(&self, instance: Instance<'tcx>) -> InstanceKey {
        let mut key = self.with_args(instance.def_id(), instance.args);
        let hash = self.name_unprinted(&mut key, instance.def_id(), instance.args);
        let name_len = key.len();
        if let Some(hash) = hash {
            push_identity_hash(&mut key, hash);
        }
        InstanceKey { key, name_len }
    }

    /// Names in `name`, the printed path of `def_id` with `args`, the closures of `args` by their
    /// paths and appends `#` and the hash of the crates that it does not tell apart, as
    /// [`Names::instance_key`] does.
    pub(crate) fn append_unprinted(
        &self,
        name: &mut String,
        def_id: DefId,
        args: GenericArgs<'tcx>,
    ) {
        if let Some(hash) = self.name_unprinted(name, def_id, args) {
            push_identity_hash(name, hash);
        }
    }

    /// Names in `name`, which prints `ty` from `from` to its end, the closures of `ty` by their
    /// paths and appends `#` and the hash of the crates that it does not tell apart, as
    /// [`Names::instance_key`] does.
    pub(crate) fn append_unprinted_ty(&self, name: &mut String, from: usize, ty: Ty<'tcx>) {
        let mut unprinted = Vec::new();
        let def_path = |did| self.def_path(did);
        let mut hasher = unprinted_ty_identity(
            self.tcx,
            &self.shared,
            &def_path,
            &name[from..],
            ty,
            &mut unprinted,
        );
        self.name_by_path(name, from, &unprinted, &mut hasher);
        if let Some(hasher) = hasher {
            push_identity_hash(name, hasher.finish());
        }
    }

    /// Names by their paths ([`Names::name_by_path`]) the closure-like types of `args` that
    /// `name`, the printed path of `def_id` with `args`, does not tell apart, and returns the
    /// hash of what the name leaves out ([`unprinted_identity`]), if anything.
    fn name_unprinted(
        &self,
        name: &mut String,
        def_id: DefId,
        args: GenericArgs<'tcx>,
    ) -> Option<u64> {
        let mut unprinted = Vec::new();
        let def_path = |did| self.def_path(did);
        let mut hasher = unprinted_identity(
            self.tcx,
            &self.shared,
            &def_path,
            name,
            def_id,
            args,
            &mut unprinted,
        );
        self.name_by_path(name, 0, &unprinted, &mut hasher);
        hasher.as_ref().map(FxHasher::finish)
    }

    /// Names each closure-like type of `types` in `name` after `from`, which prints it by its
    /// span (`{closure@src/lib.rs:6:11: 6:18}`), by its path with the arguments of its parent
    /// instead (`{closure@parse::<u8>::{closure#0}}`), as the compiler prints a closure of another
    /// crate: the span is the same for every instance of the parent. The path names the closures
    /// of those arguments the same way, down to any depth, and `hasher` receives the hash of the
    /// crates that it leaves out. `types` come in the order of `name`; for one that `name` does
    /// not print by its span, `hasher` receives its path.
    fn name_by_path(
        &self,
        name: &mut String,
        mut from: usize,
        types: &[Ty<'tcx>],
        hasher: &mut Option<FxHasher>,
    ) {
        for ty in types {
            let (TyKind::Closure(def_id, args)
            | TyKind::Coroutine(def_id, args)
            | TyKind::CoroutineClosure(def_id, args)
            | TyKind::CoroutineWitness(def_id, args)) = *ty.kind()
            else {
                continue;
            };
            let mut path = self.with_args(def_id, args);
            let unprinted = self.name_unprinted(&mut path, def_id, args);
            let span = self
                .tcx
                .sess
                .source_map()
                .span_to_diagnostic_string(self.tcx.def_span(def_id));
            let printed = format!("@{span}}}");
            if let Some(at) = name[from..].find(&printed) {
                let start = from + at + 1;
                name.replace_range(start..start + span.len(), &path);
                from = start + path.len();
            } else {
                path.hash(hasher.get_or_insert_default());
            }
            if let Some(unprinted) = unprinted {
                hasher.get_or_insert_default().write_u64(unprinted);
            }
        }
    }

    /// The name of a type in witnesses, without the global allocator argument.
    pub(crate) fn ty(&self, ty: Ty<'tcx>) -> String {
        strip_global_alloc_suffix(self.unalias(ty.to_string()))
    }

    /// `name` with each path of `aliases` that starts a path in it replaced, the longest first.
    fn unalias(&self, name: String) -> String {
        replace_path_prefixes(name, &self.aliases, &self.alias_heads)
    }
}

/// `text` with each path of `aliases` replaced where it starts a path of `text` (not after an
/// identifier character, `:`, `'` or `#`) of more than one segment and ends at the end of a
/// segment, the longest first: a path of one segment (`_`, a type parameter) names a crate only
/// before `::`. `heads` holds the first segment of each path of `aliases`. Allocates only for a
/// replacement.
fn replace_path_prefixes(
    text: String,
    aliases: &FxHashMap<String, String>,
    heads: &[String],
) -> String {
    if !heads.iter().any(|head| text.contains(head.as_str())) {
        return text;
    }
    let is_ident = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || !byte.is_ascii();
    let segment_end = |from: usize| {
        from + text.as_bytes()[from..]
            .iter()
            .take_while(|&&byte| is_ident(byte))
            .count()
    };
    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut copied = 0;
    let mut at = 0;
    while at < bytes.len() {
        let starts_path = is_ident(bytes[at])
            && (at == 0
                || !(is_ident(bytes[at - 1]) || matches!(bytes[at - 1], b':' | b'\'' | b'#')));
        if !starts_path {
            at += 1;
            continue;
        }
        let head_end = segment_end(at);
        if !heads
            .iter()
            .any(|head| head.as_bytes() == &bytes[at..head_end])
        {
            at = head_end;
            continue;
        }
        let mut end = head_end;
        while bytes[end..].starts_with(b"::") && bytes.get(end + 2).is_some_and(|&b| is_ident(b)) {
            end = segment_end(end + 2);
        }
        if end == head_end {
            at = end;
            continue;
        }
        // The longest alias that starts the path: the prefixes end at the ends of its segments.
        let longest = std::iter::successors(Some(end), |&prefix_end| {
            text[at..prefix_end].rfind("::").map(|sep| at + sep)
        })
        .find_map(|prefix_end| Some((prefix_end, aliases.get(&text[at..prefix_end])?)));
        if let Some((prefix_end, replacement)) = longest {
            out.push_str(&text[copied..at]);
            out.push_str(replacement);
            copied = prefix_end;
            at = prefix_end;
        } else {
            at = end;
        }
    }
    if copied == 0 {
        return text;
    }
    out.push_str(&text[copied..]);
    out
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
    use super::replace_path_prefixes;
    use rustc_hash::FxHashMap;

    #[test]
    fn an_alias_replaces_the_start_of_a_path() {
        for (name, aliases, input, expected) in [
            (
                "the module path of an extern crate becomes the crate name",
                &[("block::alloc", "alloc")][..],
                "<block::alloc::vec::Vec<block::alloc::string::String>>::push",
                "<alloc::vec::Vec<alloc::string::String>>::push",
            ),
            (
                "a longer path that ends with the alias keeps its name",
                &[("block::alloc", "alloc")],
                "superblock::alloc::f(outer::block::alloc::f)",
                "superblock::alloc::f(outer::block::alloc::f)",
            ),
            (
                "an item re-exported by a dependency, also in a qualified path and an argument",
                &[("reexp::Condvar", "std::sync::Condvar")],
                "<std::sync::Mutex<reexp::Condvar> as core::fmt::Debug>::fmt(reexp::Condvar::notify_one)",
                "<std::sync::Mutex<std::sync::Condvar> as core::fmt::Debug>::fmt(std::sync::Condvar::notify_one)",
            ),
            (
                "an item alias ends at the end of a segment",
                &[("reexp::Condvar", "std::sync::Condvar")],
                "reexp::CondvarExt::wake",
                "reexp::CondvarExt::wake",
            ),
            (
                "the longest alias first",
                &[("dep::alloc", "alloc"), ("dep::alloc::sync", "std::sync")],
                "dep::alloc::sync::Arc::<dep::alloc::vec::Vec<u8>>::new",
                "std::sync::Arc::<alloc::vec::Vec<u8>>::new",
            ),
            (
                "a crate printed as one segment only before `::`",
                &[("_", "alloc")],
                "_::vec::Vec::<_>::push",
                "alloc::vec::Vec::<_>::push",
            ),
            (
                "a lifetime is not a path",
                &[("a", "alloc")],
                "&'a a::vec::Vec<u8>",
                "&'a alloc::vec::Vec<u8>",
            ),
        ] {
            let aliases: FxHashMap<String, String> = aliases
                .iter()
                .map(|&(path, replacement)| (path.to_owned(), replacement.to_owned()))
                .collect();
            let mut heads: Vec<String> = aliases
                .keys()
                .map(|path| path.split("::").next().unwrap_or(path).to_owned())
                .collect();
            heads.dedup();
            assert_eq!(
                replace_path_prefixes(input.to_owned(), &aliases, &heads),
                expected,
                "case `{name}`"
            );
        }
    }
}
