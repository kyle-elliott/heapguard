//! The models of the other collections, `collect` and `to_vec`.

use super::{CollectionOp, Query, SemanticModelSummary};
use crate::effects::{EffectSummary, HeapEffects};
use crate::types::{AbstractCount, AbstractPredicate, AbstractSize, AllocationKind};

impl Query<'_> {
    /// `VecDeque`, `BTreeMap`, `BTreeSet` and `HashSet` construction and insertion.
    pub(super) fn collections(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "alloc::collections::vec_deque::VecDeque::new"
                | "alloc::collections::vec_deque::VecDeque::default"
                | "alloc::collections::btree::map::BTreeMap::new"
                | "alloc::collections::btree::map::BTreeMap::default"
                | "alloc::collections::btree::set::BTreeSet::new"
                | "alloc::collections::btree::set::BTreeSet::default"
                | "alloc::collections::binary_heap::BinaryHeap::new"
                | "alloc::collections::binary_heap::BinaryHeap::default"
        ) {
            let op = if self.norm.contains("VecDeque") {
                CollectionOp::VecDequeNew
            } else {
                CollectionOp::BTreeNew
            };
            return Some(self.model(
                op,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
            ));
        }

        if matches!(
            self.norm,
            "alloc::collections::vec_deque::VecDeque::with_capacity"
                | "alloc::collections::vec_deque::VecDeque::with_capacity_in"
        ) {
            if self.zst || self.ctx.const_capacity_arg == Some(0) {
                return Some(self.model(
                    CollectionOp::VecDequeWithCapacity,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::VecDequeWithCapacity,
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    AllocationKind::Conditional,
                    self.elem_size(),
                    AbstractPredicate::NonZeroCapacity,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["RawVec::with_capacity_in", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "alloc::collections::vec_deque::VecDeque::push_back"
                | "alloc::collections::vec_deque::VecDeque::push_front"
                | "alloc::collections::vec_deque::VecDeque::reserve"
        ) {
            if self.zst {
                return Some(self.model(
                    CollectionOp::VecDequePush,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::VecDequePush,
                    EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                    AllocationKind::Conditional,
                    self.elem_size(),
                    AbstractPredicate::CapacityExhausted,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["VecDeque::grow", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "alloc::collections::btree::map::BTreeMap::insert"
                | "alloc::collections::btree::set::BTreeSet::insert"
        ) {
            return Some(
                self.model(
                    CollectionOp::BTreeInsert,
                    EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                    AllocationKind::Conditional,
                    AbstractSize::Unknown,
                    AbstractPredicate::CapacityExhausted,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .implementation_specific()
                .via(&["allocator::allocate"]),
            );
        }

        None
    }

    /// `HashMap<K, V>` and `HashSet<T>` construction and growth.
    pub(super) fn hash_maps(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "std::collections::hash::map::HashMap::new"
                | "std::collections::hash::map::HashMap::default"
                | "std::collections::hash::map::HashMap::with_hasher"
                | "std::collections::HashMap::new"
                | "std::collections::HashMap::default"
                | "std::collections::HashMap::with_hasher"
                | "std::collections::hash::set::HashSet::new"
                | "std::collections::hash::set::HashSet::default"
                | "std::collections::hash::set::HashSet::with_hasher"
                | "std::collections::HashSet::new"
                | "std::collections::HashSet::default"
                | "std::collections::HashSet::with_hasher"
        ) {
            return Some(self.model(
                CollectionOp::HashMapNew,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
            ));
        }

        if matches!(
            self.norm,
            "std::collections::hash::map::HashMap::with_capacity"
                | "std::collections::hash::map::HashMap::with_capacity_and_hasher"
                | "std::collections::HashMap::with_capacity"
                | "std::collections::HashMap::with_capacity_and_hasher"
                | "std::collections::hash::set::HashSet::with_capacity"
                | "std::collections::hash::set::HashSet::with_capacity_and_hasher"
                | "std::collections::HashSet::with_capacity"
                | "std::collections::HashSet::with_capacity_and_hasher"
        ) {
            if self.ctx.const_capacity_arg == Some(0) {
                return Some(self.model(
                    CollectionOp::HashMapWithCapacity,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::HashMapWithCapacity,
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    AllocationKind::Conditional,
                    AbstractSize::Unknown,
                    AbstractPredicate::NonZeroCapacity,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .implementation_specific()
                .via(&["hashbrown::RawTable::with_capacity", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "std::collections::hash::map::HashMap::insert"
                | "std::collections::HashMap::insert"
                | "std::collections::hash::map::HashMap::reserve"
                | "std::collections::HashMap::reserve"
                | "std::collections::hash::set::HashSet::insert"
                | "std::collections::HashSet::insert"
                | "std::collections::hash::set::HashSet::reserve"
                | "std::collections::HashSet::reserve"
        ) {
            let op = if self.norm.ends_with("reserve") {
                CollectionOp::HashMapReserve
            } else {
                CollectionOp::HashMapInsert
            };
            return Some(
                self.model(
                    op,
                    EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                    AllocationKind::Conditional,
                    AbstractSize::Unknown,
                    AbstractPredicate::CapacityExhausted,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .implementation_specific()
                .via(&["hashbrown::RawTable::reserve_rehash", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "std::collections::hash::map::HashMap::clear"
                | "std::collections::HashMap::clear"
                | "std::collections::hash::set::HashSet::clear"
                | "std::collections::HashSet::clear"
        ) {
            return Some(self.model(
                CollectionOp::VecClear,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
            ));
        }

        None
    }

    /// `Iterator::collect` and `FromIterator`.
    pub(super) fn collect(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "core::iter::traits::iterator::Iterator::collect"
                | "alloc::vec::Vec::from_iter"
                | "alloc::string::String::from_iter"
                | "std::collections::hash::map::HashMap::from_iter"
        ) {
            if self.zst && self.norm.contains("Vec") {
                return Some(self.model(
                    CollectionOp::IterCollect,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::IterCollect,
                    EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
                    AllocationKind::Conditional,
                    AbstractSize::Unknown,
                    AbstractPredicate::IteratorDependent,
                    AbstractCount::Unbounded,
                )
                .implementation_specific()
                .via(&[
                    "FromIterator::from_iter",
                    "RawVec::grow_one",
                    "allocator::allocate",
                ]),
            );
        }

        None
    }

    /// `<[T]>::to_vec` and `to_owned`.
    pub(super) fn slice_to_vec(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "alloc::slice::to_vec" | "alloc::slice::to_owned" | "slice::to_vec"
        ) {
            if self.zst {
                return Some(self.model(
                    CollectionOp::SliceToVec,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::SliceToVec,
                    EffectSummary::conditional(HeapEffects::ALLOCATE),
                    AllocationKind::Conditional,
                    self.elem_size(),
                    AbstractPredicate::NonEmptyInput,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .via(&["RawVec::with_capacity_in", "allocator::allocate"]),
            );
        }

        None
    }
}
