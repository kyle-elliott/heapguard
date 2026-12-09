//! The abstract values of the locals: buffers with their length and capacity, `Cow`
//! variants, integers and references.

use super::{Interval, LenCapRelation, LocalId};
use heapguard_models::AbstractSize;
use serde::{Deserialize, Serialize};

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
}

/// Outcome of executing an abstract `push` / `reserve` on `AbstractVec`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectionEffectOutcome {
    /// Provably allocation-free (either ZST or `len < capacity` guaranteed).
    AllocationFree {
        /// Why the call cannot allocate.
        reason: String,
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
        }
    }

    #[must_use]
    /// An empty buffer of at least `cap` elements, as `Vec::with_capacity` makes it.
    pub fn with_capacity(cap: Interval, elem_size: AbstractSize) -> Self {
        // `Vec::with_capacity(n)` guarantees `capacity >= n` (typically exact `n` for std Global).
        let relation = if cap.definitely_nonzero() {
            LenCapRelation::StrictlyLess
        } else if cap.definitely_zero() {
            LenCapRelation::Equal
        } else {
            LenCapRelation::LessOrEqual
        };
        Self {
            len: Interval::exact(0),
            capacity: Interval::at_least(cap.min),
            elem_size,
            relation,
        }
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
        }
    }

    #[must_use]
    /// The elements are zero-sized, so the buffer never allocates.
    pub fn is_zst(&self) -> bool {
        self.elem_size == AbstractSize::Zero
    }

    /// Allocation-free state update for `push` during fixpoint iterations that do not collect
    /// diagnostics.
    pub(crate) fn step_push(&mut self) {
        let within = self.is_zst()
            || self.len.definitely_lt(self.capacity)
            || self.relation == LenCapRelation::StrictlyLess;
        self.len = self.len.add_const(1);
        if self.is_zst() {
            return;
        }
        if within {
            self.refresh_relation_after_grow_within_cap();
        } else {
            self.capacity = Interval::at_least(self.capacity.min.max(self.len.min));
            self.relation = LenCapRelation::LessOrEqual;
        }
    }

    /// Allocation-free state update for `push_loop` during fixpoint iterations.
    pub(crate) fn step_push_loop(&mut self, trip_count: Interval) {
        if self.is_zst() {
            self.len = self.len.add(trip_count);
            return;
        }
        if trip_count.definitely_zero() {
            return;
        }
        let end_len = self.len.add(trip_count);
        if let Some(end_max) = end_len.max
            && end_max <= self.capacity.min
        {
            self.len = end_len;
            self.relation = if end_max < self.capacity.min {
                LenCapRelation::StrictlyLess
            } else if self.len.as_exact() == self.capacity.as_exact() {
                LenCapRelation::Equal
            } else {
                LenCapRelation::LessOrEqual
            };
        } else {
            self.len = end_len;
            self.capacity = Interval::at_least(self.capacity.min.max(self.len.min));
            self.relation = LenCapRelation::LessOrEqual;
        }
    }

    /// Allocation-free state update for `reserve` during fixpoint iterations.
    pub(crate) fn step_reserve(&mut self, additional: Interval) {
        if self.is_zst() || additional.definitely_zero() {
            return;
        }
        let needed = self.len.add(additional);
        if needed.definitely_le(self.capacity) {
            return;
        }
        self.capacity = Interval::at_least(self.capacity.min.max(needed.min));
        self.relation = if additional.definitely_nonzero() {
            LenCapRelation::StrictlyLess
        } else {
            LenCapRelation::LessOrEqual
        };
    }

    /// Allocation-free state update for `shrink_to_fit` during fixpoint iterations.
    pub(crate) fn step_shrink_to_fit(&mut self) {
        if self.is_zst()
            || self.relation == LenCapRelation::Equal
            || (self.len.as_exact().is_some() && self.len.as_exact() == self.capacity.as_exact())
        {
            return;
        }
        self.capacity = Interval::at_least(self.len.min);
        self.relation = LenCapRelation::LessOrEqual;
    }

    /// Allocation-free state update for `resize` during fixpoint iterations.
    pub(crate) fn step_resize(&mut self, new_len: Interval) {
        if self.is_zst() {
            self.len = new_len;
            return;
        }
        if new_len.definitely_le(self.capacity) || new_len.definitely_le(self.len) {
            self.len = new_len;
            self.refresh_relation_after_grow_within_cap();
        } else {
            self.len = new_len;
            self.capacity = Interval::at_least(self.capacity.min.max(self.len.min));
            self.relation = LenCapRelation::LessOrEqual;
        }
    }

    /// Allocation-free state update for `push_bulk` during fixpoint iterations.
    pub(crate) fn step_push_bulk(&mut self, count: Interval) {
        if self.is_zst() || count.definitely_zero() {
            return;
        }
        let end_len = self.len.add(count);
        if end_len.definitely_le(self.capacity) {
            self.len = end_len;
            self.refresh_relation_after_grow_within_cap();
        } else {
            self.len = end_len;
            self.capacity = Interval::at_least(self.capacity.min.max(self.len.min));
            self.relation = LenCapRelation::LessOrEqual;
        }
    }

    fn refresh_relation_after_grow_within_cap(&mut self) {
        self.relation = if self.len.definitely_lt(self.capacity) {
            LenCapRelation::StrictlyLess
        } else if self.len.as_exact().is_some() && self.len.as_exact() == self.capacity.as_exact() {
            LenCapRelation::Equal
        } else if self.len.definitely_le(self.capacity) {
            LenCapRelation::LessOrEqual
        } else {
            LenCapRelation::Unknown
        };
    }

    /// Abstract transfer function for `Vec::push(value)`.
    pub fn push(&mut self) -> CollectionEffectOutcome {
        if self.is_zst() {
            self.len = self.len.add_const(1);
            return CollectionEffectOutcome::AllocationFree {
                reason: "zero-sized element type".into(),
            };
        }

        let outcome = if self.len.definitely_lt(self.capacity)
            || self.relation == LenCapRelation::StrictlyLess
        {
            let detail = match (self.len.max, self.capacity.min) {
                (Some(l), c) => format!("len ({l}) < capacity ({c})"),
                _ => "len < capacity".into(),
            };
            CollectionEffectOutcome::AllocationFree { reason: detail }
        } else if self.relation == LenCapRelation::Equal
            || (self.len.as_exact().is_some() && self.len.as_exact() == self.capacity.as_exact())
        {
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
        };

        // Post-state update: `len' = len + 1`
        self.len = self.len.add_const(1);
        match outcome {
            CollectionEffectOutcome::AllocationFree { .. } => {
                self.relation = if self.len.definitely_lt(self.capacity) {
                    LenCapRelation::StrictlyLess
                } else if self.len.as_exact().is_some()
                    && self.len.as_exact() == self.capacity.as_exact()
                {
                    LenCapRelation::Equal
                } else if self.len.definitely_le(self.capacity) {
                    LenCapRelation::LessOrEqual
                } else {
                    LenCapRelation::Unknown
                };
            }
            CollectionEffectOutcome::CapacityExhausted { .. }
            | CollectionEffectOutcome::Conditional { .. } => {
                // After a growth, capacity is at least `len'`, usually doubled.
                let new_min_cap = self.capacity.min.max(self.len.min);
                self.capacity = Interval::at_least(new_min_cap);
                self.relation = LenCapRelation::LessOrEqual;
            }
        }

        outcome
    }

    /// Abstract transfer function for a loop executing `push` `trip_count` times
    /// (e.g., `for i in 0..128 { v.push(i); }`).
    pub fn push_loop(&mut self, trip_count: Interval) -> CollectionEffectOutcome {
        if self.is_zst() {
            self.len = self.len.add(trip_count);
            return CollectionEffectOutcome::AllocationFree {
                reason: "zero-sized element type".into(),
            };
        }

        if trip_count.definitely_zero() {
            return CollectionEffectOutcome::AllocationFree {
                reason: "0 loop iterations".into(),
            };
        }

        // All iterations stay within capacity iff `len_max + trip_max <= cap_min`!
        let end_len = self.len.add(trip_count);
        if let Some(end_max) = end_len.max
            && end_max <= self.capacity.min
        {
            let start_min = self.len.min;
            let cap_min = self.capacity.min;
            self.len = end_len;
            self.relation = if end_max < cap_min {
                LenCapRelation::StrictlyLess
            } else if self.len.as_exact() == self.capacity.as_exact() {
                LenCapRelation::Equal
            } else {
                LenCapRelation::LessOrEqual
            };
            return CollectionEffectOutcome::AllocationFree {
                reason: format!(
                    "loop pushes ({start_min}..{end_max}) stay within capacity ({cap_min})"
                ),
            };
        }

        // Otherwise capacity may be exhausted during the loop
        self.len = end_len;
        self.capacity = Interval::at_least(self.capacity.min.max(self.len.min));
        self.relation = LenCapRelation::LessOrEqual;
        CollectionEffectOutcome::Conditional {
            size: self.elem_size.clone(),
        }
    }

    /// Abstract transfer function for `Vec::reserve(additional)`.
    pub fn reserve(&mut self, additional: Interval) -> CollectionEffectOutcome {
        if self.is_zst() || additional.definitely_zero() {
            return CollectionEffectOutcome::AllocationFree {
                reason: "zero additional capacity or ZST".into(),
            };
        }

        let needed = self.len.add(additional);
        if needed.definitely_le(self.capacity) {
            return CollectionEffectOutcome::AllocationFree {
                reason: "len + additional <= capacity".into(),
            };
        }

        let new_min_cap = self.capacity.min.max(needed.min);
        self.capacity = Interval::at_least(new_min_cap);
        self.relation = if additional.definitely_nonzero() {
            LenCapRelation::StrictlyLess
        } else {
            LenCapRelation::LessOrEqual
        };
        CollectionEffectOutcome::Conditional {
            size: self.elem_size.clone(),
        }
    }

    /// `clear`: the length becomes zero and the buffer stays.
    pub fn clear(&mut self) {
        self.len = Interval::exact(0);
        self.relation = if self.capacity.definitely_nonzero() {
            LenCapRelation::StrictlyLess
        } else if self.capacity.definitely_zero() {
            LenCapRelation::Equal
        } else {
            LenCapRelation::LessOrEqual
        };
    }

    /// `pop`: the length shrinks by one.
    pub fn pop(&mut self) {
        self.len = self.len.sub_const(1);
        self.relation = if self.len.definitely_lt(self.capacity) {
            LenCapRelation::StrictlyLess
        } else if self.len.definitely_le(self.capacity) {
            LenCapRelation::LessOrEqual
        } else {
            LenCapRelation::Unknown
        };
    }

    /// `truncate`: the length shrinks to at most `new_len`.
    pub fn truncate(&mut self, new_len: Interval) {
        let min = self.len.min.min(new_len.min);
        let max = match (self.len.max, new_len.max) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        self.len = Interval { min, max };
        self.relation = if self.len.definitely_lt(self.capacity) {
            LenCapRelation::StrictlyLess
        } else if self.len.definitely_le(self.capacity) {
            LenCapRelation::LessOrEqual
        } else {
            LenCapRelation::Unknown
        };
    }

    /// Abstract transfer function for `Vec::shrink_to_fit` and `Vec::shrink_to`.
    ///
    /// When `len == capacity`, shrinking is a no-op; otherwise capacity may shrink down to `len`,
    /// so subsequent pushes can no longer rely on prior spare capacity.
    pub fn shrink_to_fit(&mut self) -> CollectionEffectOutcome {
        if self.is_zst() {
            return CollectionEffectOutcome::AllocationFree {
                reason: "zero-sized element type".into(),
            };
        }
        if self.relation == LenCapRelation::Equal
            || (self.len.as_exact().is_some() && self.len.as_exact() == self.capacity.as_exact())
        {
            return CollectionEffectOutcome::AllocationFree {
                reason: "len == capacity".into(),
            };
        }
        self.capacity = Interval::at_least(self.len.min);
        self.relation = LenCapRelation::LessOrEqual;
        CollectionEffectOutcome::Conditional {
            size: self.elem_size.clone(),
        }
    }

    /// Abstract transfer function for `Vec::resize(new_len, ...)` and `Vec::resize_with(new_len, ...)`.
    pub fn resize(&mut self, new_len: Interval) -> CollectionEffectOutcome {
        if self.is_zst() {
            self.len = new_len;
            return CollectionEffectOutcome::AllocationFree {
                reason: "zero-sized element type".into(),
            };
        }
        if new_len.definitely_le(self.capacity) || new_len.definitely_le(self.len) {
            let cap_min = self.capacity.min;
            let max_len = new_len.max.unwrap_or(new_len.min);
            self.len = new_len;
            self.relation = if self.len.definitely_lt(self.capacity) {
                LenCapRelation::StrictlyLess
            } else if self.len.as_exact().is_some()
                && self.len.as_exact() == self.capacity.as_exact()
            {
                LenCapRelation::Equal
            } else {
                LenCapRelation::LessOrEqual
            };
            return CollectionEffectOutcome::AllocationFree {
                reason: format!("new len ({max_len}) <= capacity ({cap_min})"),
            };
        }
        let outcome = if self.capacity.max.is_some_and(|c| new_len.min > c) {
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
        };
        self.len = new_len;
        self.capacity = Interval::at_least(self.capacity.min.max(self.len.min));
        self.relation = LenCapRelation::LessOrEqual;
        outcome
    }

    /// Abstract transfer function for pushing `count` items/bytes at once
    /// (e.g., `String::push_str("abc")` with known byte length `count = [3, 3]`).
    pub fn push_bulk(&mut self, count: Interval) -> CollectionEffectOutcome {
        if self.is_zst() || count.definitely_zero() {
            return CollectionEffectOutcome::AllocationFree {
                reason: "zero-length push or ZST".into(),
            };
        }
        let end_len = self.len.add(count);
        if end_len.definitely_le(self.capacity) {
            let cap_min = self.capacity.min;
            let end_max = end_len.max.unwrap_or(end_len.min);
            self.len = end_len;
            self.relation = if self.len.definitely_lt(self.capacity) {
                LenCapRelation::StrictlyLess
            } else if self.len.as_exact().is_some()
                && self.len.as_exact() == self.capacity.as_exact()
            {
                LenCapRelation::Equal
            } else {
                LenCapRelation::LessOrEqual
            };
            return CollectionEffectOutcome::AllocationFree {
                reason: format!("bulk push ({end_max}) stays within capacity ({cap_min})"),
            };
        }

        let detail = match (
            self.len.as_exact(),
            count.as_exact(),
            self.capacity.as_exact(),
        ) {
            (Some(l), Some(n), Some(c)) if l + n > c => {
                format!("capacity exhausted ({} > {c})", l + n)
            }
            _ => "capacity exhausted".into(),
        };
        self.len = end_len;
        self.capacity = Interval::at_least(self.capacity.min.max(self.len.min));
        self.relation = LenCapRelation::LessOrEqual;
        CollectionEffectOutcome::CapacityExhausted {
            size: self.elem_size.clone(),
            detail,
        }
    }

    #[must_use]
    /// The least state that covers both states.
    pub fn join(&self, other: &Self) -> Self {
        Self {
            len: self.len.join(other.len),
            capacity: self.capacity.join(other.capacity),
            elem_size: self.elem_size.join(&other.elem_size),
            relation: self.relation.join(other.relation),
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
}
