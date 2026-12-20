//! The models of the other collections, `collect` and `to_vec`.

use super::{
    Call, CollectTarget, CollectionOp, CompanionKind, CompanionTiming, ContextNeeds,
    ElemCloneSource, InPlaceCollect, SemanticModelSummary,
};
use crate::effects::{EffectSummary, HeapEffects};
use crate::types::{AbstractPredicate, AbstractSize};

/// The models of `VecDeque`, the B-trees, the hash tables of the standard library and of
/// `hashbrown`, `collect` and `to_vec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CollectionModel {
    /// `VecDeque::new` and `default`: never allocate.
    DequeNew,
    /// `VecDeque::with_capacity(n)`: allocates unless `n` or the element is zero.
    DequeWithCapacity,
    /// `VecDeque::push_back` and `push_front`: grow when the capacity is exhausted.
    DequePush,
    /// `VecDeque::reserve` and `reserve_exact`: grow when the spare capacity is short.
    DequeReserve,
    /// `new` and `default` of `BTreeMap`, `BTreeSet` and `BinaryHeap`: never allocate.
    BTreeNew,
    /// `BTreeMap::insert` and `BTreeSet::insert`: compare the key with the keys of the tree, may
    /// allocate a node, and drop the key that they get for a key of the tree.
    BTreeInsert,
    /// `new`, `default` and `with_hasher` of `HashMap` and `HashSet`: never allocate, and build
    /// a `RandomState` but in `with_hasher`.
    HashMapNew,
    /// `with_capacity` and `with_capacity_and_hasher` of `HashMap` and `HashSet`: allocate
    /// unless the capacity is zero, and build a `RandomState` but in
    /// `with_capacity_and_hasher`.
    HashMapWithCapacity,
    /// `HashMap::reserve` and `HashSet::reserve`: grow when the spare capacity is short, hash
    /// the keys again into the new table, and free the old one.
    HashMapReserve,
    /// `HashMap::insert` and `HashSet::insert`: hash the key and compare it with the keys of its
    /// bucket, grow when the table is full (freeing the old table), and drop the key that they
    /// get for a key of the table.
    HashMapInsert,
    /// `HashMap::clear`: keeps the table and drops the entries.
    HashMapClear,
    /// The probe loops of every lookup and insertion of hashbrown's table, `(&self, hash, eq:
    /// &mut dyn FnMut(usize) -> bool)`: they read the control bytes and call `eq` for each
    /// candidate bucket. A model calls `eq` at the call site, where the closure that compares the
    /// keys is known; a walk of the body would need a specialization for each closure.
    HashTableProbe,
    /// The errors of a failed growth of hashbrown's table: `Fallibility::capacity_overflow`
    /// returns `TryReserveError::CapacityOverflow` or panics with a fixed message, `alloc_err`
    /// returns `TryReserveError::AllocError` or calls `handle_alloc_error`. The copy of the
    /// standard library ships without their MIR.
    HashTableError,
    /// `reserve_rehash_inner(&mut self, alloc, additional, hasher, fallibility, layout, drop)`:
    /// moves the elements into a new table and frees the old one; like the probes, a model calls
    /// the hasher at the call site, where its closure is known.
    HashTableReserveRehash,
    /// `resize_inner(&mut self, alloc, capacity, hasher, fallibility, layout)`: moves the
    /// elements into a new table (larger, or smaller from `shrink_to`) and frees the old one.
    HashTableResize,
    /// `rehash_in_place(&mut self, hasher, size_of, drop)`: moves the elements within the table.
    HashTableRehashInPlace,
    /// `Iterator::collect`: allocates for an allocating target, whose `FromIterator` the walk
    /// reads otherwise.
    IterCollect,
    /// `<Vec<T> as FromIterator<T>>::from_iter`.
    VecFromIter,
    /// `FromIterator::from_iter` of `String`.
    StringFromIter,
    /// `FromIterator::from_iter` of `HashMap`.
    HashMapFromIter,
    /// `<[T]>::to_vec` and `to_owned`: allocate a copy and clone the elements.
    SliceToVec,
}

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

impl CollectionModel {
    /// The summary of the call of [`Call`]; `None` for a `collect` into a target without a
    /// model.
    pub(super) fn evaluate(self, call: &Call<'_>) -> Option<SemanticModelSummary> {
        Some(match self {
            Self::DequeNew => SemanticModelSummary::free(CollectionOp::VecDequeNew),
            Self::DequeWithCapacity => call.with_capacity(
                CollectionOp::VecDequeWithCapacity,
                &["RawVec::with_capacity_in", "allocator::allocate"],
            ),
            Self::DequePush => call.grow(
                CollectionOp::VecDequePush,
                &["VecDeque::grow", "allocator::allocate"],
            ),
            Self::DequeReserve => call.reserve(
                CollectionOp::VecReserve,
                &["VecDeque::grow", "allocator::allocate"],
            ),
            Self::BTreeNew => SemanticModelSummary::free(CollectionOp::BTreeNew),
            Self::BTreeInsert => SemanticModelSummary::conditional_grow(
                CollectionOp::BTreeInsert,
                AbstractSize::Unknown,
                AbstractPredicate::CapacityExhausted,
            )
            .via(&["allocator::allocate"])
            .with_companion(CompanionKind::OrdKey)
            .with_companion(CompanionKind::ElemDrop { type_args: 1 }),
            Self::HashMapNew => {
                SemanticModelSummary::free(CollectionOp::HashMapNew).with_hasher_of(call.ctx)
            }
            Self::HashMapWithCapacity => call
                .with_capacity(
                    CollectionOp::HashMapWithCapacity,
                    &["hashbrown::RawTable::with_capacity", "allocator::allocate"],
                )
                .with_hasher_of(call.ctx),
            Self::HashMapReserve => call
                .reserve(
                    CollectionOp::HashMapReserve,
                    &["hashbrown::RawTable::reserve_rehash", "allocator::allocate"],
                )
                .frees_buffer()
                .with_companion(CompanionKind::HashKey { eq: false }),
            Self::HashMapInsert => SemanticModelSummary::conditional_grow(
                CollectionOp::HashMapInsert,
                call.ctx.op_elem_size(CollectionOp::HashMapInsert),
                AbstractPredicate::CapacityExhausted,
            )
            .via(&["hashbrown::RawTable::reserve_rehash", "allocator::allocate"])
            .frees_buffer()
            .with_companion(CompanionKind::HashKey { eq: true })
            .with_companion(CompanionKind::ElemDrop { type_args: 1 }),
            // The entries `(K, V)` of a `HashMap<K, V, S>`.
            Self::HashMapClear => SemanticModelSummary::free(CollectionOp::VecClear)
                .with_companion(CompanionKind::ElemDrop { type_args: 2 }),
            Self::HashTableProbe => SemanticModelSummary::free(CollectionOp::HashTableProbe)
                .with_companion(CompanionKind::FnMutArg {
                    arg_idx: 2,
                    timing: CompanionTiming::IfModelFree,
                }),
            Self::HashTableError => SemanticModelSummary::free(CollectionOp::ZeroAllocMove),
            Self::HashTableReserveRehash => rehash_grow(rehash(3, Some(6))),
            Self::HashTableResize => rehash_grow(rehash(3, None)),
            Self::HashTableRehashInPlace => {
                SemanticModelSummary::free(CollectionOp::HashTableRehash)
                    .with_companion(rehash(1, Some(3)))
            }
            Self::IterCollect => {
                // A target that the compiler does not tell may be a table.
                let target = call.ctx.collect_target.unwrap_or(CollectTarget::HashMap);
                if target == CollectTarget::Unmodeled {
                    return None;
                }
                collect(call, target, CompanionKind::IteratorNext)
            }
            Self::VecFromIter => collect(
                call,
                CollectTarget::Vec,
                CompanionKind::IntoIterNext { arg_idx: 0 },
            ),
            Self::StringFromIter => collect(
                call,
                CollectTarget::String,
                CompanionKind::IntoIterNext { arg_idx: 0 },
            ),
            Self::HashMapFromIter => collect(
                call,
                CollectTarget::HashMap,
                CompanionKind::IntoIterNext { arg_idx: 0 },
            ),
            Self::SliceToVec => {
                let companion = CompanionKind::ElemClone {
                    source: ElemCloneSource::FirstTypeArg,
                    timing: CompanionTiming::IfModelFree,
                };
                if call.zst {
                    return Some(
                        SemanticModelSummary::free(CollectionOp::SliceToVec)
                            .with_companion(companion),
                    );
                }
                SemanticModelSummary::conditional_alloc(
                    CollectionOp::SliceToVec,
                    call.ctx.elem_type_size(),
                    AbstractPredicate::NonEmptyInput,
                )
                .via(&["RawVec::with_capacity_in", "allocator::allocate"])
                .with_companion(companion)
            }
        })
    }

    /// The facts of the call that [`CollectionModel::evaluate`] and the walk read.
    pub(super) const fn context_needs(self) -> ContextNeeds {
        match self {
            // Functions of `hashbrown`, outside the sysroot, whose walk builds no facts; the
            // operations of a hash table, which fix the size of an element
            // ([`CollectionOp::fixed_elem_size`]); and its clear, which allocates nothing and
            // whose entries `(K, V)` are no type argument of the call.
            Self::HashTableProbe
            | Self::HashTableError
            | Self::HashTableReserveRehash
            | Self::HashTableResize
            | Self::HashTableRehashInPlace
            | Self::HashMapReserve
            | Self::HashMapInsert
            | Self::HashMapClear => ContextNeeds::empty(),
            Self::HashMapNew | Self::HashMapWithCapacity => ContextNeeds::HASHER,
            Self::IterCollect => ContextNeeds::ELEM_LAYOUT
                .union(ContextNeeds::COLLECT_TARGET)
                .union(ContextNeeds::IN_PLACE)
                .union(ContextNeeds::HASHER),
            Self::VecFromIter | Self::StringFromIter => {
                ContextNeeds::ELEM_LAYOUT.union(ContextNeeds::IN_PLACE)
            }
            Self::HashMapFromIter => ContextNeeds::ELEM_LAYOUT
                .union(ContextNeeds::IN_PLACE)
                .union(ContextNeeds::HASHER),
            Self::DequeNew
            | Self::DequeWithCapacity
            | Self::DequePush
            | Self::DequeReserve
            | Self::BTreeNew
            | Self::BTreeInsert
            | Self::SliceToVec => ContextNeeds::ELEM_LAYOUT,
        }
    }
}

/// The companion of a rehash: the hasher of signature parameter `hasher_arg` and the drop
/// function of `drop_arg`.
const fn rehash(hasher_arg: usize, drop_arg: Option<usize>) -> CompanionKind {
    CompanionKind::HashTableRehash {
        hasher_arg,
        drop_arg,
    }
}

/// A rehash into a new table, with `companion`.
fn rehash_grow(companion: CompanionKind) -> SemanticModelSummary {
    SemanticModelSummary::conditional_grow(
        CollectionOp::HashTableRehash,
        AbstractSize::Unknown,
        AbstractPredicate::CapacityExhausted,
    )
    .via(&[
        "hashbrown::raw::RawTableInner::prepare_resize",
        "allocator::allocate",
    ])
    .frees_buffer()
    .with_companion(companion)
}

/// A `collect` or `from_iter` into `target` (a `Vec`, a `String` or a `HashMap`) with
/// `companion`, the steps of its iterator. It drops the iterator, its argument 0, after the last
/// step. A `Vec` keeps the items; a `String` keeps their bytes and drops them; a `HashMap`
/// hashes and compares their keys, drops the key and the old value of a key that it has, and
/// frees its old table when it grows.
fn collect(
    call: &Call<'_>,
    target: CollectTarget,
    companion: CompanionKind,
) -> SemanticModelSummary {
    let into_vec = target == CollectTarget::Vec;
    let summary = collect_buffer(call, into_vec)
        .with_companion(companion)
        .with_companion(CompanionKind::IterDrop {
            arg_idx: 0,
            items: !into_vec,
        });
    if target != CollectTarget::HashMap {
        return summary;
    }
    summary
        .frees_buffer()
        .with_hasher_of(call.ctx)
        .with_companion(CompanionKind::HashKey { eq: true })
}

/// The buffer of a `collect` or `from_iter` into a `Vec` when `into_vec`, otherwise into a
/// `String` or a `HashMap`.
fn collect_buffer(call: &Call<'_>, into_vec: bool) -> SemanticModelSummary {
    if call.zst && into_vec {
        return SemanticModelSummary::free(CollectionOp::IterCollect);
    }
    if let Some(in_place) = &call.ctx.in_place_collect {
        // The reuse of the source buffer is an optimization of the current standard library,
        // which it does not promise.
        match in_place.reuse() {
            Some(BufferReuse::Whole) => {
                return SemanticModelSummary::free(CollectionOp::IterCollect);
            }
            // A destination item that merges several source items can leave no whole element
            // in the buffer: the shrink to zero bytes frees it.
            Some(BufferReuse::Shrink) => {
                let shrink = if in_place.merge_by > Some(1) {
                    HeapEffects::REALLOCATE | HeapEffects::DEALLOCATE
                } else {
                    HeapEffects::REALLOCATE
                };
                return SemanticModelSummary::new(
                    CollectionOp::IterCollect,
                    EffectSummary::conditional(shrink),
                    AbstractSize::Unknown,
                    AbstractPredicate::Custom(std::borrow::Cow::Borrowed("capacity shrink")),
                )
                .via(&[
                    "from_iter_in_place",
                    "Global::shrink",
                    "allocator::reallocate",
                ]);
            }
            None => {}
        }
    }
    SemanticModelSummary::new(
        CollectionOp::IterCollect,
        EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
        AbstractSize::Unknown,
        AbstractPredicate::IteratorDependent,
    )
    .via(&[
        "FromIterator::from_iter",
        "RawVec::grow_one",
        "allocator::allocate",
    ])
}
