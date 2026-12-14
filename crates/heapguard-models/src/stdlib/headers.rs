//! The models of the header maps of the `http` and `tonic` crates, which the walk would otherwise
//! summarize with the allocation of their non-zero capacity branch.

use super::{CollectionOp, Query, SemanticModelSummary};
use crate::types::AbstractSize;

/// The crates of which some functions have a model: `hashbrown` (the table behind the `HashMap` of
/// the standard library and behind `indexmap`: the probes and the rehash of its raw table), `http`
/// and `tonic`.
const MODELED_DEPENDENCIES: [&str; 3] = ["hashbrown", "http", "tonic"];

/// Whether functions of the crate `krate` (other than the standard library) have models.
#[must_use]
pub fn has_dependency_models(krate: &str) -> bool {
    MODELED_DEPENDENCIES.contains(&krate)
}

impl Query<'_> {
    /// `http::HeaderMap::with_capacity(n)` allocates its index and entry tables unless `n` is
    /// zero; `tonic::metadata::MetadataMap::with_capacity(n)` wraps it. A constant capacity at
    /// the call refines them like `HashMap::with_capacity`.
    pub(super) fn header_maps(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "http::HeaderMap::with_capacity"
                | "http::header::HeaderMap::with_capacity"
                | "http::header::map::HeaderMap::with_capacity"
                | "tonic::metadata::MetadataMap::with_capacity"
                | "tonic::metadata::map::MetadataMap::with_capacity"
        ) {
            return Some(
                self.with_capacity(
                    CollectionOp::HashMapWithCapacity,
                    false,
                    Some(AbstractSize::Unknown),
                    &["http::HeaderMap::try_with_capacity", "allocator::allocate"],
                )
                .implementation_specific(),
            );
        }

        None
    }
}
