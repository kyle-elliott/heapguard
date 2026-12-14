//! The models of the other collections, `collect` and `to_vec`.

use super::{
    CollectionOp, CompanionKind, CompanionTiming, ElemCloneSource, InPlaceCollect, Query,
    SemanticModelSummary,
};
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
    /// `VecDeque`, `BTreeMap`, `BTreeSet` and `BinaryHeap` construction and insertion.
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
            return Some(self.free(op));
        }

        if matches!(
            self.norm,
            "alloc::collections::vec_deque::VecDeque::with_capacity"
                | "alloc::collections::vec_deque::VecDeque::with_capacity_in"
        ) {
            return Some(self.with_capacity(
                CollectionOp::VecDequeWithCapacity,
                true,
                None,
                &["RawVec::with_capacity_in", "allocator::allocate"],
            ));
        }

        if matches!(
            self.norm,
            "alloc::collections::vec_deque::VecDeque::push_back"
                | "alloc::collections::vec_deque::VecDeque::push_front"
        ) {
            if self.zst {
                return Some(self.free(CollectionOp::VecDequePush));
            }
            return Some(
                self.conditional_grow(
                    CollectionOp::VecDequePush,
                    self.elem_size(),
                    AbstractPredicate::CapacityExhausted,
                )
                .via(&["VecDeque::grow", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "alloc::collections::vec_deque::VecDeque::reserve"
                | "alloc::collections::vec_deque::VecDeque::reserve_exact"
        ) {
            return Some(self.reserve(
                CollectionOp::VecReserve,
                true,
                None,
                &["VecDeque::grow", "allocator::allocate"],
            ));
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
            return Some(self.free(op));
        }

        if matches!(
            self.norm,
            "alloc::collections::vec_deque::VecDeque::pop_front"
                | "alloc::collections::vec_deque::VecDeque::pop_back"
        ) {
            return Some(self.free(CollectionOp::VecPop));
        }

        if matches!(
            self.norm,
            "alloc::collections::vec_deque::VecDeque::shrink_to_fit"
                | "alloc::collections::vec_deque::VecDeque::shrink_to"
        ) {
            return Some(self.shrink(CollectionOp::VecShrink));
        }

        if matches!(
            self.norm,
            "alloc::collections::btree::map::BTreeMap::insert"
                | "alloc::collections::btree::set::BTreeSet::insert"
        ) {
            return Some(
                self.conditional_grow(
                    CollectionOp::BTreeInsert,
                    AbstractSize::Unknown,
                    AbstractPredicate::CapacityExhausted,
                )
                .implementation_specific()
                .via(&["allocator::allocate"]),
            );
        }

        None
    }

    /// `HashMap<K, V>` and `HashSet<T>` construction and growth, and the probes of hashbrown's
    /// table for a key.
    pub(super) fn hash_maps(&self) -> Option<SemanticModelSummary> {
        if matches!(
            self.norm,
            "std::collections::hash::map::HashMap::new"
                | "std::collections::hash::map::HashMap::default"
                | "std::collections::hash::map::HashMap::with_hasher"
                | "std::collections::hash::set::HashSet::new"
                | "std::collections::hash::set::HashSet::default"
                | "std::collections::hash::set::HashSet::with_hasher"
        ) {
            return Some(self.free(CollectionOp::HashMapNew));
        }

        if matches!(
            self.norm,
            "std::collections::hash::map::HashMap::with_capacity"
                | "std::collections::hash::map::HashMap::with_capacity_and_hasher"
                | "std::collections::hash::set::HashSet::with_capacity"
                | "std::collections::hash::set::HashSet::with_capacity_and_hasher"
        ) {
            return Some(
                self.with_capacity(
                    CollectionOp::HashMapWithCapacity,
                    false,
                    Some(AbstractSize::Unknown),
                    &["hashbrown::RawTable::with_capacity", "allocator::allocate"],
                )
                .implementation_specific(),
            );
        }

        if matches!(
            self.norm,
            "std::collections::hash::map::HashMap::reserve"
                | "std::collections::hash::set::HashSet::reserve"
        ) {
            return Some(
                self.reserve(
                    CollectionOp::HashMapReserve,
                    false,
                    Some(AbstractSize::Unknown),
                    &["hashbrown::RawTable::reserve_rehash", "allocator::allocate"],
                )
                .implementation_specific(),
            );
        }

        if matches!(
            self.norm,
            "std::collections::hash::map::HashMap::insert"
                | "std::collections::hash::set::HashSet::insert"
        ) {
            return Some(
                self.conditional_grow(
                    CollectionOp::HashMapInsert,
                    AbstractSize::Unknown,
                    AbstractPredicate::CapacityExhausted,
                )
                .implementation_specific()
                .via(&["hashbrown::RawTable::reserve_rehash", "allocator::allocate"]),
            );
        }

        if matches!(
            self.norm,
            "std::collections::hash::map::HashMap::clear"
                | "std::collections::hash::set::HashSet::clear"
        ) {
            return Some(self.free(CollectionOp::VecClear));
        }

        // The probe loops of every lookup and insertion: `(&self, hash, eq: &mut dyn FnMut(usize)
        // -> bool)`. They read the control bytes and call `eq` for each candidate bucket. A model
        // calls `eq` at the call site, where the closure that compares the keys is known; a walk
        // of the body would need a specialization for each closure.
        if matches!(
            self.norm,
            "hashbrown::raw::RawTableInner::find_inner"
                | "hashbrown::raw::RawTableInner::find_or_find_insert_index_inner"
                | "hashbrown::raw::RawTableInner::find_or_find_insert_slot_inner"
        ) {
            return Some(
                self.free(CollectionOp::HashTableProbe)
                    .implementation_specific()
                    .with_companion(CompanionKind::FnMutArg {
                        arg_idx: 2,
                        timing: CompanionTiming::IfModelFree,
                    }),
            );
        }

        // The rehash: `reserve_rehash_inner(&mut self, alloc, additional, hasher, fallibility,
        // layout, drop)` and `resize_inner(&mut self, alloc, capacity, hasher, fallibility,
        // layout)` move the elements into a new table (larger, or smaller from `shrink_to`) and
        // free the old one, `rehash_in_place(&mut self, hasher, size_of, drop)` within the table.
        // Like the probes, a model calls the hasher at the call site, where its closure is known.
        let rehash = |hasher_arg, drop_arg| CompanionKind::HashTableRehash {
            hasher_arg,
            drop_arg,
        };
        let grow = |companion| {
            self.conditional_grow(
                CollectionOp::HashTableRehash,
                AbstractSize::Unknown,
                AbstractPredicate::CapacityExhausted,
            )
            .implementation_specific()
            .via(&[
                "hashbrown::raw::RawTableInner::prepare_resize",
                "allocator::allocate",
            ])
            .with_companion(companion)
        };
        match self.norm {
            "hashbrown::raw::RawTableInner::reserve_rehash_inner" => Some(grow(rehash(3, Some(6)))),
            "hashbrown::raw::RawTableInner::resize_inner" => Some(grow(rehash(3, None))),
            "hashbrown::raw::RawTableInner::rehash_in_place" => Some(
                self.free(CollectionOp::HashTableRehash)
                    .implementation_specific()
                    .with_companion(rehash(1, Some(3))),
            ),
            _ => None,
        }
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
            let companion = if is_iter_collect {
                CompanionKind::IteratorNext
            } else {
                CompanionKind::IntoIterNext { arg_idx: 0 }
            };
            let is_vec = self.norm.contains("Vec")
                || (is_iter_collect && self.ctx.collect_target == Some(super::CollectTarget::Vec));
            if self.zst && is_vec {
                return Some(
                    self.free(CollectionOp::IterCollect)
                        .with_companion(companion),
                );
            }
            if let Some(in_place) = &self.ctx.in_place_collect {
                match in_place.reuse() {
                    Some(BufferReuse::Whole) => {
                        return Some(
                            self.free(CollectionOp::IterCollect)
                                .implementation_specific()
                                .with_companion(companion),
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
                            ])
                            .with_companion(companion),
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
                ])
                .with_companion(companion),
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
            let companion = CompanionKind::ElemClone {
                source: ElemCloneSource::FirstTypeArg,
                timing: CompanionTiming::IfModelFree,
            };
            if self.zst {
                return Some(
                    self.free(CollectionOp::SliceToVec)
                        .with_companion(companion),
                );
            }
            return Some(
                self.conditional_alloc(
                    CollectionOp::SliceToVec,
                    self.elem_size(),
                    AbstractPredicate::NonEmptyInput,
                )
                .via(&["RawVec::with_capacity_in", "allocator::allocate"])
                .with_companion(companion),
            );
        }

        None
    }
}
