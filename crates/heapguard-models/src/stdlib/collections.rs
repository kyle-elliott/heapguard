//! The models of the other collections, `collect` and `to_vec`.

use super::{CollectionOp, InPlaceCollect, Query, SemanticModelSummary};
use crate::effects::{EffectSummary, HeapEffects};
use crate::types::{AbstractCount, AbstractPredicate, AbstractSize, AllocationKind};

/// What a `collect` in place does with the buffer of its source.
enum BufferReuse {
    /// The destination takes the buffer as it is.
    Whole,
    /// The destination takes the buffer and shrinks it when the bytes of the source capacity
    /// are not a whole number of destination elements.
    Shrink,
}

impl InPlaceCollect {
    /// The reuse of the source buffer, or `None` when the standard library collects into a new
    /// buffer: `in_place_collectible` and `needs_realloc` of `alloc::vec::in_place_collect`.
    fn reuse(&self) -> Option<BufferReuse> {
        let (source, dest) = (self.source, self.dest);
        if source.size == 0 || dest.size == 0 || source.align != dest.align {
            return None;
        }
        let fits = u128::from(source.size) * u128::from(self.merge_by?)
            >= u128::from(dest.size) * u128::from(self.expand_by?);
        if !fits {
            return None;
        }
        Some(if source.size % dest.size == 0 {
            BufferReuse::Whole
        } else {
            BufferReuse::Shrink
        })
    }
}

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
            "alloc::collections::vec_deque::VecDeque::reserve"
                | "alloc::collections::vec_deque::VecDeque::reserve_exact"
        ) {
            if self.zst || self.ctx.const_capacity_arg == Some(0) {
                return Some(self.model(
                    CollectionOp::VecReserve,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::VecReserve,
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
            "alloc::collections::vec_deque::VecDeque::clear"
                | "alloc::collections::vec_deque::VecDeque::truncate"
        ) {
            let op = if self.norm.ends_with("truncate") {
                CollectionOp::VecTruncate
            } else {
                CollectionOp::VecClear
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
            "alloc::collections::vec_deque::VecDeque::pop_front"
                | "alloc::collections::vec_deque::VecDeque::pop_back"
        ) {
            return Some(self.model(
                CollectionOp::VecPop,
                EffectSummary::bottom(),
                AllocationKind::Direct,
                AbstractSize::Zero,
                AbstractPredicate::Never,
                AbstractCount::Zero,
            ));
        }

        if matches!(
            self.norm,
            "alloc::collections::vec_deque::VecDeque::shrink_to_fit"
                | "alloc::collections::vec_deque::VecDeque::shrink_to"
        ) {
            if self.zst {
                return Some(self.model(
                    CollectionOp::VecShrink,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            return Some(
                self.model(
                    CollectionOp::VecShrink,
                    EffectSummary::conditional(HeapEffects::REALLOCATE | HeapEffects::DEALLOCATE),
                    AllocationKind::Reallocation,
                    AbstractSize::Unknown,
                    AbstractPredicate::CapacityExhausted,
                    AbstractCount::Bounded { min: 0, max: 1 },
                )
                .implementation_specific()
                .via(&["RawVec::shrink", "allocator::reallocate"]),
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
            let is_iter_collect = self.norm == "core::iter::traits::iterator::Iterator::collect";
            if is_iter_collect && self.ctx.collect_target == Some(super::CollectTarget::Unmodeled) {
                return None;
            }
            let is_vec = self.norm.contains("Vec")
                || (is_iter_collect && self.ctx.collect_target == Some(super::CollectTarget::Vec));
            if self.zst && is_vec {
                return Some(self.model(
                    CollectionOp::IterCollect,
                    EffectSummary::bottom(),
                    AllocationKind::Direct,
                    AbstractSize::Zero,
                    AbstractPredicate::Never,
                    AbstractCount::Zero,
                ));
            }
            if let Some(in_place) = &self.ctx.in_place_collect {
                match in_place.reuse() {
                    Some(BufferReuse::Whole) => {
                        return Some(
                            self.model(
                                CollectionOp::IterCollect,
                                EffectSummary::bottom(),
                                AllocationKind::Direct,
                                AbstractSize::Zero,
                                AbstractPredicate::Never,
                                AbstractCount::Zero,
                            )
                            .implementation_specific(),
                        );
                    }
                    // A destination item that merges several source items can leave no whole
                    // element in the buffer: the shrink to zero bytes frees it.
                    Some(BufferReuse::Shrink) => {
                        let shrink = if in_place.merge_by > Some(1) {
                            HeapEffects::REALLOCATE | HeapEffects::DEALLOCATE
                        } else {
                            HeapEffects::REALLOCATE
                        };
                        return Some(
                            self.model(
                                CollectionOp::IterCollect,
                                EffectSummary::conditional(shrink),
                                AllocationKind::Reallocation,
                                AbstractSize::Unknown,
                                AbstractPredicate::Custom("capacity shrink".to_owned()),
                                AbstractCount::Bounded { min: 0, max: 1 },
                            )
                            .implementation_specific()
                            .via(&[
                                "from_iter_in_place",
                                "Global::shrink",
                                "allocator::reallocate",
                            ]),
                        );
                    }
                    None => {}
                }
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
