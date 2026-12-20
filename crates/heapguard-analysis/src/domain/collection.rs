//! The abstract values of the locals: buffers with their length and capacity, `Cow`
//! variants, integers and references.

use super::{Interval, LenCapRelation, LocalId, SpareCapacity};
use heapguard_models::AbstractSize;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// Abstract state of a growable heap collection (`Vec<T>`, `String`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbstractVec {
    /// The length.
    pub len: Interval,
    /// The capacity.
    pub capacity: Interval,
    /// The size of one element.
    pub elem_size: AbstractSize,
    /// What is known of `len` against `capacity`.
    pub relation: LenCapRelation,
    /// What is known of the spare capacity against a symbolic count. The count names a local
    /// of the body under analysis, so it is never serialized.
    #[serde(skip)]
    pub spare: Option<SpareCapacity>,
}

/// Outcome of executing an abstract `push` / `reserve` on `AbstractVec`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectionEffectOutcome {
    /// Provably allocation-free (either ZST or `len < capacity` guaranteed).
    AllocationFree {
        /// Why the call cannot allocate.
        reason: Cow<'static, str>,
    },
    /// Provably triggers growth (`len == capacity` and non-ZST).
    CapacityExhausted {
        /// The size of one element.
        size: AbstractSize,
        /// The length and capacity at the call.
        detail: String,
    },
    /// May trigger growth depending on runtime capacity.
    Conditional {
        /// The size of one element.
        size: AbstractSize,
    },
}

impl AbstractVec {
    #[must_use]
    /// An empty buffer, as `Vec::new` makes it.
    pub const fn new(elem_size: AbstractSize) -> Self {
        Self {
            len: Interval::exact(0),
            capacity: Interval::exact(0),
            elem_size,
            relation: LenCapRelation::Equal,
            spare: None,
        }
    }

    #[must_use]
    /// A buffer of unknown length and capacity, such as one behind a `&mut Vec` parameter.
    pub const fn unknown(elem_size: AbstractSize) -> Self {
        Self {
            len: Interval::top(),
            capacity: Interval::top(),
            elem_size,
            relation: LenCapRelation::LessOrEqual,
            spare: None,
        }
    }

    #[must_use]
    /// An empty buffer of at least `cap` elements, as `Vec::with_capacity` makes it.
    pub fn with_capacity(cap: Interval, elem_size: AbstractSize) -> Self {
        let mut av = Self {
            len: Interval::exact(0),
            capacity: Interval::at_least(cap.min),
            elem_size,
            relation: LenCapRelation::Unknown,
            spare: None,
        };
        av.relation = if cap.definitely_nonzero() {
            LenCapRelation::StrictlyLess
        } else if cap.definitely_zero() {
            LenCapRelation::Equal
        } else {
            LenCapRelation::LessOrEqual
        };
        av
    }

    #[must_use]
    /// An empty buffer of exactly `cap` elements, the capacity that the global allocator gives.
    pub fn with_exact_capacity_hint(cap: u64, elem_size: AbstractSize) -> Self {
        let relation = if cap > 0 {
            LenCapRelation::StrictlyLess
        } else {
            LenCapRelation::Equal
        };
        Self {
            len: Interval::exact(0),
            // Model capacity lower-bound as `cap` and exact hint as `cap` unless allocator over-allocates.
            // Specifically: `min = cap, max = Some(cap)` lets us prove both:
            //   - `0..cap` pushes are strictly `< cap` (allocation-free!)
            //   - push `cap + 1` reaches `len == cap`, flagging conditional capacity-exhausted!
            capacity: Interval::exact(cap),
            elem_size,
            relation,
            spare: None,
        }
    }

    #[must_use]
    /// The buffer has no heap block to free: it never allocated (capacity 0) or its elements
    /// are zero-sized.
    pub fn holds_no_buffer(&self) -> bool {
        self.is_zst() || self.capacity.max == Some(0)
    }

    /// Forgets the spare capacity fact when it names the count or the iterator of `local`.
    pub(super) fn kill_symbol(&mut self, local: LocalId) {
        if self.spare.is_some_and(|spare| spare.mentions(local)) {
            self.spare = None;
        }
    }

    /// The entry into a loop over the iterator `iter`, whose items are at most the count
    /// `bound`: a spare capacity of at least `bound` covers every item of `iter`.
    pub(super) fn enter_loop(&mut self, iter: LocalId, bound: Option<LocalId>) {
        if let Some(SpareCapacity::AtLeast(count)) = self.spare
            && bound == Some(count)
        {
            self.spare = Some(SpareCapacity::CoversIter {
                iter,
                credit: false,
            });
        }
    }

    /// `iter` yielded an item: one more slot than `iter` has items left.
    pub(super) fn iter_yielded(&mut self, iter: LocalId) {
        if let Some(SpareCapacity::CoversIter {
            iter: covered,
            credit,
        }) = &mut self.spare
            && *covered == iter
        {
            *credit = true;
        }
    }

    /// The spare capacity fact after a push that takes one slot (`one_slot`) or up to four
    /// (a `char` into a `String`).
    fn spare_after_push(&self, one_slot: bool) -> Option<SpareCapacity> {
        match self.spare {
            Some(SpareCapacity::CoversIter { iter, credit: true }) if one_slot => {
                Some(SpareCapacity::CoversIter {
                    iter,
                    credit: false,
                })
            }
            _ => None,
        }
    }

    #[must_use]
    /// The elements are zero-sized, so the buffer never allocates.
    pub fn is_zst(&self) -> bool {
        self.elem_size == AbstractSize::Zero
    }

    const fn is_exact_len_eq_cap(&self) -> bool {
        matches!(
            (self.len.as_exact(), self.capacity.as_exact()),
            (Some(l), Some(c)) if l == c
        )
    }

    const fn refresh_relation(&mut self) {
        self.relation = if self.len.definitely_lt(self.capacity) {
            LenCapRelation::StrictlyLess
        } else if self.is_exact_len_eq_cap() {
            LenCapRelation::Equal
        } else if self.len.definitely_le(self.capacity) {
            LenCapRelation::LessOrEqual
        } else {
            LenCapRelation::Unknown
        };
    }

    fn grow_after_overflow(&mut self) {
        self.capacity = Interval::at_least(self.capacity.min.max(self.len.min));
        self.relation = LenCapRelation::LessOrEqual;
    }

    /// Allocation-free state update for `push` during fixpoint iterations.
    pub(crate) fn step_push(&mut self, one_slot: bool) {
        let _ = self.push_impl::<false>(one_slot);
    }

    /// Abstract transfer function for `Vec::push(value)`. `one_slot` is false for a push that
    /// may take more than one slot of capacity (a `char` into a `String` takes up to four).
    pub fn push(&mut self, one_slot: bool) -> CollectionEffectOutcome {
        self.push_impl::<true>(one_slot)
            .unwrap_or_else(|| CollectionEffectOutcome::Conditional {
                size: self.elem_size.clone(),
            })
    }

    fn push_impl<const RECORD: bool>(&mut self, one_slot: bool) -> Option<CollectionEffectOutcome> {
        if self.is_zst() {
            self.len = self.len.add_const(1);
            return RECORD.then(|| CollectionEffectOutcome::AllocationFree {
                reason: "zero-sized element type".into(),
            });
        }

        let by_interval =
            self.len.definitely_lt(self.capacity) || self.relation == LenCapRelation::StrictlyLess;
        let by_credit = one_slot
            && matches!(
                self.spare,
                Some(SpareCapacity::CoversIter { credit: true, .. })
            );
        let within = by_interval || by_credit;
        let outcome = if RECORD {
            Some(if within {
                let detail = match (by_interval, self.len.max, self.capacity.min) {
                    (true, Some(l), c) => Cow::Owned(format!("len ({l}) < capacity ({c})")),
                    (true, None, _) => Cow::Borrowed("len < capacity"),
                    (false, ..) => {
                        Cow::Borrowed("the spare capacity covers the items left in the loop")
                    }
                };
                CollectionEffectOutcome::AllocationFree { reason: detail }
            } else if self.relation == LenCapRelation::Equal || self.is_exact_len_eq_cap() {
                let detail = match (self.len.as_exact(), self.capacity.as_exact()) {
                    (Some(l), Some(c)) => format!("capacity exhausted ({l}/{c})"),
                    _ => "len == capacity".into(),
                };
                CollectionEffectOutcome::CapacityExhausted {
                    size: self.elem_size.clone(),
                    detail,
                }
            } else {
                CollectionEffectOutcome::Conditional {
                    size: self.elem_size.clone(),
                }
            })
        } else {
            None
        };

        self.len = self.len.add_const(1);
        self.spare = self.spare_after_push(one_slot);
        if within {
            self.refresh_relation();
        } else {
            self.grow_after_overflow();
        }
        outcome
    }

    /// `calls` calls of `push_within_capacity` (one, or the trips of a collapsed loop): each
    /// increases the length by one while it is below the capacity, and never grows the buffer.
    pub(crate) fn push_within_capacity(&mut self, calls: Interval) {
        let max_len = self.len.add(calls).min_bound(self.capacity);
        self.len = self.len.join(max_len);
        self.spare = self.spare_after_push(true);
        self.refresh_relation();
    }

    /// Allocation-free state update for `push_loop` during fixpoint iterations.
    pub(crate) fn step_push_loop(&mut self, trip_count: Interval) {
        let _ = self.push_loop_impl::<false>(trip_count);
    }

    /// Abstract transfer function for a loop executing `push` `trip_count` times
    /// (e.g., `for i in 0..128 { v.push(i); }`).
    pub fn push_loop(&mut self, trip_count: Interval) -> CollectionEffectOutcome {
        self.push_loop_impl::<true>(trip_count).unwrap_or_else(|| {
            CollectionEffectOutcome::Conditional {
                size: self.elem_size.clone(),
            }
        })
    }

    fn push_loop_impl<const RECORD: bool>(
        &mut self,
        trip_count: Interval,
    ) -> Option<CollectionEffectOutcome> {
        if self.is_zst() {
            self.len = self.len.add(trip_count);
            return RECORD.then(|| CollectionEffectOutcome::AllocationFree {
                reason: "zero-sized element type".into(),
            });
        }
        if trip_count.definitely_zero() {
            return RECORD.then(|| CollectionEffectOutcome::AllocationFree {
                reason: "0 loop iterations".into(),
            });
        }

        // All iterations stay within capacity iff `len_max + trip_max <= cap_min`.
        let end_len = self.len.add(trip_count);
        if let Some(end_max) = end_len.max
            && end_max <= self.capacity.min
        {
            let start_min = self.len.min;
            let cap_min = self.capacity.min;
            self.len = end_len;
            self.spare = None;
            self.refresh_relation();
            return RECORD.then(|| CollectionEffectOutcome::AllocationFree {
                reason: Cow::Owned(format!(
                    "loop pushes ({start_min}..{end_max}) stay within capacity ({cap_min})"
                )),
            });
        }

        self.len = end_len;
        self.spare = None;
        self.grow_after_overflow();
        RECORD.then(|| CollectionEffectOutcome::Conditional {
            size: self.elem_size.clone(),
        })
    }

    /// Allocation-free state update for `reserve` during fixpoint iterations.
    pub(crate) fn step_reserve(&mut self, additional: Interval, counted_by: Option<LocalId>) {
        let _ = self.reserve_impl::<false>(additional, counted_by);
    }

    /// Abstract transfer function for `Vec::reserve(additional)` and `reserve_exact`.
    /// `counted_by` names the symbolic count that `additional` equals, when it has one.
    pub fn reserve(
        &mut self,
        additional: Interval,
        counted_by: Option<LocalId>,
    ) -> CollectionEffectOutcome {
        self.reserve_impl::<true>(additional, counted_by)
            .unwrap_or_else(|| CollectionEffectOutcome::Conditional {
                size: self.elem_size.clone(),
            })
    }

    fn reserve_impl<const RECORD: bool>(
        &mut self,
        additional: Interval,
        counted_by: Option<LocalId>,
    ) -> Option<CollectionEffectOutcome> {
        if self.is_zst() || additional.definitely_zero() {
            return RECORD.then(|| CollectionEffectOutcome::AllocationFree {
                reason: "zero additional capacity or ZST".into(),
            });
        }

        // The capacity never shrinks, so an earlier spare capacity fact still holds.
        if let Some(count) = counted_by {
            self.spare = Some(SpareCapacity::AtLeast(count));
        }
        let needed = self.len.add(additional);
        if needed.definitely_le(self.capacity) {
            return RECORD.then(|| CollectionEffectOutcome::AllocationFree {
                reason: "len + additional <= capacity".into(),
            });
        }

        self.capacity = Interval::at_least(self.capacity.min.max(needed.min));
        self.relation = if additional.definitely_nonzero() {
            LenCapRelation::StrictlyLess
        } else {
            LenCapRelation::LessOrEqual
        };
        RECORD.then(|| CollectionEffectOutcome::Conditional {
            size: self.elem_size.clone(),
        })
    }

    /// `clear`: the length becomes zero and the buffer stays.
    pub fn clear(&mut self) {
        self.len = Interval::exact(0);
        self.refresh_relation();
    }

    /// `pop`: the length shrinks by one.
    pub fn pop(&mut self) {
        self.len = self.len.sub_const(1);
        self.refresh_relation();
    }

    /// `truncate`: the length shrinks to at most `new_len`.
    pub fn truncate(&mut self, new_len: Interval) {
        self.len = self.len.min_bound(new_len);
        self.refresh_relation();
    }

    /// Allocation-free state update for `shrink_to_fit` during fixpoint iterations.
    pub(crate) fn step_shrink_to_fit(&mut self) {
        let _ = self.shrink_to_fit_impl::<false>();
    }

    /// Abstract transfer function for `Vec::shrink_to_fit` and `Vec::shrink_to`.
    ///
    /// When `len == capacity`, shrinking is a no-op; otherwise capacity may shrink down to `len`,
    /// so subsequent pushes can no longer rely on prior spare capacity.
    pub fn shrink_to_fit(&mut self) -> CollectionEffectOutcome {
        self.shrink_to_fit_impl::<true>()
            .unwrap_or_else(|| CollectionEffectOutcome::Conditional {
                size: self.elem_size.clone(),
            })
    }

    fn shrink_to_fit_impl<const RECORD: bool>(&mut self) -> Option<CollectionEffectOutcome> {
        if self.is_zst() {
            return RECORD.then(|| CollectionEffectOutcome::AllocationFree {
                reason: "zero-sized element type".into(),
            });
        }
        if self.relation == LenCapRelation::Equal || self.is_exact_len_eq_cap() {
            return RECORD.then(|| CollectionEffectOutcome::AllocationFree {
                reason: "len == capacity".into(),
            });
        }
        self.capacity = Interval::at_least(self.len.min);
        self.relation = LenCapRelation::LessOrEqual;
        self.spare = None;
        RECORD.then(|| CollectionEffectOutcome::Conditional {
            size: self.elem_size.clone(),
        })
    }

    /// Allocation-free state update for `resize` during fixpoint iterations.
    pub(crate) fn step_resize(&mut self, new_len: Interval) {
        let _ = self.resize_impl::<false>(new_len);
    }

    /// Abstract transfer function for `Vec::resize(new_len, ...)` and `Vec::resize_with(new_len, ...)`.
    pub fn resize(&mut self, new_len: Interval) -> CollectionEffectOutcome {
        self.resize_impl::<true>(new_len)
            .unwrap_or_else(|| CollectionEffectOutcome::Conditional {
                size: self.elem_size.clone(),
            })
    }

    fn resize_impl<const RECORD: bool>(
        &mut self,
        new_len: Interval,
    ) -> Option<CollectionEffectOutcome> {
        if self.is_zst() {
            self.len = new_len;
            return RECORD.then(|| CollectionEffectOutcome::AllocationFree {
                reason: "zero-sized element type".into(),
            });
        }
        self.spare = None;
        if new_len.definitely_le(self.capacity) || new_len.definitely_le(self.len) {
            let cap_min = self.capacity.min;
            let max_len = new_len.max.unwrap_or(new_len.min);
            self.len = new_len;
            self.refresh_relation();
            return RECORD.then(|| CollectionEffectOutcome::AllocationFree {
                reason: Cow::Owned(format!("new len ({max_len}) <= capacity ({cap_min})")),
            });
        }
        let outcome = if RECORD {
            Some(if self.capacity.max.is_some_and(|c| new_len.min > c) {
                CollectionEffectOutcome::CapacityExhausted {
                    size: self.elem_size.clone(),
                    detail: format!(
                        "resize ({}) > capacity ({})",
                        new_len.min, self.capacity.min
                    ),
                }
            } else {
                CollectionEffectOutcome::Conditional {
                    size: self.elem_size.clone(),
                }
            })
        } else {
            None
        };
        self.len = new_len;
        self.grow_after_overflow();
        outcome
    }

    /// Allocation-free state update for `push_bulk` during fixpoint iterations.
    pub(crate) fn step_push_bulk(&mut self, count: Interval, counted_by: Option<LocalId>) {
        let _ = self.push_bulk_impl::<false>(count, counted_by);
    }

    /// Abstract transfer function for pushing `count` items/bytes at once
    /// (e.g., `String::push_str("abc")` with known byte length `count = [3, 3]`).
    /// `counted_by` names the symbolic count that `count` equals, when it has one.
    pub fn push_bulk(
        &mut self,
        count: Interval,
        counted_by: Option<LocalId>,
    ) -> CollectionEffectOutcome {
        self.push_bulk_impl::<true>(count, counted_by)
            .unwrap_or_else(|| CollectionEffectOutcome::Conditional {
                size: self.elem_size.clone(),
            })
    }

    fn push_bulk_impl<const RECORD: bool>(
        &mut self,
        count: Interval,
        counted_by: Option<LocalId>,
    ) -> Option<CollectionEffectOutcome> {
        if self.is_zst() {
            self.len = self.len.add(count);
            return RECORD.then(|| CollectionEffectOutcome::AllocationFree {
                reason: "zero-length push or ZST".into(),
            });
        }
        if count.definitely_zero() {
            return RECORD.then(|| CollectionEffectOutcome::AllocationFree {
                reason: "zero-length push or ZST".into(),
            });
        }
        let end_len = self.len.add(count);
        let reserved = matches!(
            (self.spare.take(), counted_by),
            (Some(SpareCapacity::AtLeast(spare)), Some(count)) if spare == count
        );
        if reserved {
            self.len = end_len;
            self.refresh_relation();
            if self.relation == LenCapRelation::Unknown {
                self.relation = LenCapRelation::LessOrEqual;
            }
            return RECORD.then(|| CollectionEffectOutcome::AllocationFree {
                reason: "bulk push of the reserved length".into(),
            });
        }
        if end_len.definitely_le(self.capacity) {
            let cap_min = self.capacity.min;
            let end_max = end_len.max.unwrap_or(end_len.min);
            self.len = end_len;
            self.refresh_relation();
            return RECORD.then(|| CollectionEffectOutcome::AllocationFree {
                reason: Cow::Owned(format!(
                    "bulk push ({end_max}) stays within capacity ({cap_min})"
                )),
            });
        }

        let outcome = if RECORD {
            Some(if self.capacity.max.is_some_and(|c| end_len.min > c) {
                let detail = match (
                    self.len.as_exact(),
                    count.as_exact(),
                    self.capacity.as_exact(),
                ) {
                    (Some(l), Some(n), Some(c)) => {
                        format!("capacity exhausted ({} > {c})", l.saturating_add(n))
                    }
                    _ => "capacity exhausted".into(),
                };
                CollectionEffectOutcome::CapacityExhausted {
                    size: self.elem_size.clone(),
                    detail,
                }
            } else {
                CollectionEffectOutcome::Conditional {
                    size: self.elem_size.clone(),
                }
            })
        } else {
            None
        };
        self.len = end_len;
        self.grow_after_overflow();
        outcome
    }

    #[must_use]
    /// The least state that covers both states.
    pub fn join(&self, other: &Self) -> Self {
        Self {
            len: self.len.join(other.len),
            capacity: self.capacity.join(other.capacity),
            elem_size: self.elem_size.join(&other.elem_size),
            relation: self.relation.join(other.relation),
            spare: SpareCapacity::join(self.spare, other.spare),
        }
    }

    #[must_use]
    /// Widening of `self` by `next` at loop headers so growing bounds terminate.
    pub fn widen(&self, next: &Self) -> Self {
        Self {
            len: self.len.widen(next.len),
            capacity: self.capacity.widen(next.capacity),
            elem_size: self.elem_size.join(&next.elem_size),
            relation: self.relation.join(next.relation),
            spare: SpareCapacity::join(self.spare, next.spare),
        }
    }
}

/// Enum discriminant domain for `Cow<'_, B>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CowState {
    /// The value borrows.
    Borrowed,
    /// The value owns its data.
    Owned,
    /// Either variant.
    Unknown,
}

impl CowState {
    #[must_use]
    /// The least state that covers both states.
    pub const fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Borrowed, Self::Borrowed) => Self::Borrowed,
            (Self::Owned, Self::Owned) => Self::Owned,
            _ => Self::Unknown,
        }
    }
}

/// Abstract value tracked per MIR local.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AbstractValue {
    /// An integer.
    Int(Interval),
    /// A growable buffer.
    Vec(AbstractVec),
    /// A `Cow`.
    Cow(CowState),
    /// Tracks `&mut local` or `&local` back to the target local so `(&mut v).push(x)` updates `v`!
    RefTo(LocalId),
    #[default]
    /// Anything.
    Unknown,
}

impl AbstractValue {
    #[must_use]
    /// The least value that covers both values.
    pub fn join(&self, other: &Self) -> Self {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => Self::Int(a.join(*b)),
            (Self::Vec(a), Self::Vec(b)) => Self::Vec(a.join(b)),
            (Self::Cow(a), Self::Cow(b)) => Self::Cow(a.join(*b)),
            (Self::RefTo(a), Self::RefTo(b)) if a == b => Self::RefTo(*a),
            _ => Self::Unknown,
        }
    }

    #[must_use]
    /// Widening of `self` by `next` at loop headers.
    pub fn widen(&self, next: &Self) -> Self {
        match (self, next) {
            (Self::Int(a), Self::Int(b)) => Self::Int(a.widen(*b)),
            (Self::Vec(a), Self::Vec(b)) => Self::Vec(a.widen(b)),
            (Self::Cow(a), Self::Cow(b)) => Self::Cow(a.join(*b)),
            (Self::RefTo(a), Self::RefTo(b)) if a == b => Self::RefTo(*a),
            _ => Self::Unknown,
        }
    }
}
