//! Symbolic counts: runtime values (a capacity argument, the end of a range, the length of a
//! slice) that the interpreter knows only by the definition that produced them, the spare
//! capacity that a buffer has for such a count, and the iterators that yield at most that many
//! items.
//!
//! A count is named by the local whose definition produced it: `n` names the value of `n`, and
//! `xs` names the length of the slice or collection that `xs` holds or refers to. The lowering
//! marks each definition of such a local, and the interpreter then forgets every fact that
//! names the local, so a name always means the value of the latest definition.

use super::LocalId;

/// How a derived local counts relative to the local it derives from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymKind {
    /// The same count: a copy, a reference, the length of a collection (`PtrMetadata`, `len`),
    /// a slice of the whole collection (`deref`, `as_slice`).
    Same,
    /// An iterator that yields at most that many items: a range `start..n`, an iterator over a
    /// collection, an adapter (`enumerate`, `map`, `filter`, `take`, ...) of such an iterator.
    AtMost,
}

/// What a local counts, by the name of a count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum SymFact {
    /// The integer value, or the length of the collection, equals the count.
    Equal(LocalId),
    /// The iterator yields at most the count of items.
    AtMost(LocalId),
}

impl SymFact {
    /// The fact of a local that derives from a local with this fact.
    pub(super) const fn derive(self, kind: SymKind) -> Self {
        match (self, kind) {
            (Self::Equal(count), SymKind::Same) => Self::Equal(count),
            (Self::Equal(count) | Self::AtMost(count), SymKind::AtMost)
            | (Self::AtMost(count), SymKind::Same) => Self::AtMost(count),
        }
    }

    /// The name of the count.
    pub(super) const fn count(self) -> LocalId {
        match self {
            Self::Equal(count) | Self::AtMost(count) => count,
        }
    }
}

/// What is known of the spare capacity (`capacity - len`) of a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpareCapacity {
    /// At least the count: after `with_capacity(n)`, `reserve(n)` or `reserve_exact(n)`.
    AtLeast(LocalId),
    /// At least the number of items that the iterator `iter` has left, plus one when `credit`
    /// is set: `iter` has just yielded an item that no push has taken yet.
    CoversIter {
        /// The iterator local.
        iter: LocalId,
        /// One more slot than `iter` has items left.
        credit: bool,
    },
}

impl SpareCapacity {
    /// The fact that holds after either of two paths.
    pub(super) fn join(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        match (a, b) {
            (
                Some(Self::CoversIter { iter, credit: c1 }),
                Some(Self::CoversIter {
                    iter: other,
                    credit: c2,
                }),
            ) if iter == other => Some(Self::CoversIter {
                iter,
                credit: c1 && c2,
            }),
            (a, b) if a == b => a,
            _ => None,
        }
    }

    /// The fact names the count or the iterator of `local`.
    pub(super) fn mentions(self, local: LocalId) -> bool {
        match self {
            Self::AtLeast(count) => count == local,
            Self::CoversIter { iter, .. } => iter == local,
        }
    }
}
