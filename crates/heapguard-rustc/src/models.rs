//! The models of the callees of a crate analysis: the specs of `heapguard-models` resolved to the
//! items of the loaded crates ([`ModelIndex`]), the signature guard of the purity rules
//! ([`guard`]), the facts of a call that a semantic model reads ([`call_type_context`]), the
//! self-check of the specs ([`check_specs`]), and the allocators that the user names
//! (`--allocator`, [`CustomAllocators`]).

mod check;
mod context;
mod guard;
mod index;

pub(crate) use check::{check_signature_guard, check_specs};
pub(crate) use context::call_type_context;
pub(crate) use index::{ModelIndex, is_pure_core_type};

use heapguard_models::{
    AllocatorTerminal, custom_allocator_terminal, normalize_def_path, normalize_def_path_cow,
    path_ends_with,
};

/// The functions that the user names as allocators (`--allocator`), by the suffix of their
/// normalized printed path, as 0.1.4 matched them. The rules of the user move to canonical paths
/// with the other user rules; until then, the walk prints a callee's path only when the user names
/// an allocator.
#[derive(Debug, Default)]
pub(crate) struct CustomAllocators {
    /// The normalized paths of the user's allocator functions.
    paths: Vec<String>,
}

impl CustomAllocators {
    /// The allocators of the paths `paths`.
    pub(crate) fn new(paths: &[String]) -> Self {
        Self {
            paths: paths.iter().map(|path| normalize_def_path(path)).collect(),
        }
    }

    /// Whether the user names no allocator.
    pub(crate) fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// The terminal of the function printed as `def_path` when the user names it as an
    /// allocator.
    pub(crate) fn terminal(&self, def_path: &str) -> Option<AllocatorTerminal> {
        let norm = normalize_def_path_cow(def_path);
        self.paths
            .iter()
            .any(|path| path_ends_with(&norm, path))
            .then(|| custom_allocator_terminal(norm.into_owned()))
    }
}
