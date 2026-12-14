//! The models of the header maps of the `http` and `tonic` crates, which the walk would otherwise
//! summarize with the allocation of their non-zero capacity branch.

use super::{CollectionOp, Query, SemanticModelSummary};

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
                    &["http::HeaderMap::try_with_capacity", "allocator::allocate"],
                )
                .implementation_specific(),
            );
        }

        None
    }
}
