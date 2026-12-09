//! The numeric domain: intervals of lengths, capacities and trip counts, and the relation
//! between the length and the capacity of a buffer.

use serde::{Deserialize, Serialize};

/// Non-negative integer interval `[min, max]` (`max == None` represents `+∞`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Interval {
    /// The least value.
    pub min: u64,
    /// The greatest value; `None` for no bound.
    pub max: Option<u64>,
}

impl Interval {
    #[must_use]
    /// The interval of one value.
    pub const fn exact(v: u64) -> Self {
        Self {
            min: v,
            max: Some(v),
        }
    }

    #[must_use]
    /// The interval from `min` to `max`.
    pub const fn range(min: u64, max: u64) -> Self {
        Self {
            min,
            max: Some(max),
        }
    }

    #[must_use]
    /// The interval of every value from `min`.
    pub const fn at_least(min: u64) -> Self {
        Self { min, max: None }
    }

    #[must_use]
    /// The interval of every value.
    pub const fn top() -> Self {
        Self { min: 0, max: None }
    }

    #[must_use]
    /// The one value of the interval, when it holds one.
    pub const fn as_exact(self) -> Option<u64> {
        match self.max {
            Some(max) if self.min == max => Some(self.min),
            _ => None,
        }
    }

    #[must_use]
    /// Every value is zero.
    pub const fn definitely_zero(self) -> bool {
        matches!(self.max, Some(0)) && self.min == 0
    }

    #[must_use]
    /// No value is zero.
    pub const fn definitely_nonzero(self) -> bool {
        self.min > 0
    }

    #[must_use]
    /// Every value is less than every value of `other`.
    pub const fn definitely_lt(self, other: Self) -> bool {
        match self.max {
            Some(self_max) => self_max < other.min,
            None => false,
        }
    }

    #[must_use]
    /// Every value is at most every value of `other`.
    pub const fn definitely_le(self, other: Self) -> bool {
        match self.max {
            Some(self_max) => self_max <= other.min,
            None => false,
        }
    }

    #[must_use]
    /// The sums, saturating.
    pub const fn add(self, other: Self) -> Self {
        let min = self.min.saturating_add(other.min);
        let max = match (self.max, other.max) {
            (Some(a), Some(b)) => a.checked_add(b),
            _ => None,
        };
        Self { min, max }
    }

    #[must_use]
    /// The sums with `c`, saturating.
    pub const fn add_const(self, c: u64) -> Self {
        self.add(Self::exact(c))
    }

    #[must_use]
    /// The differences with `c`, saturating at zero.
    pub const fn sub_const(self, c: u64) -> Self {
        let min = self.min.saturating_sub(c);
        let max = match self.max {
            Some(m) => Some(m.saturating_sub(c)),
            None => None,
        };
        Self { min, max }
    }

    #[must_use]
    /// The differences, saturating at zero.
    pub const fn sub(self, other: Self) -> Self {
        let min = match other.max {
            Some(omax) => self.min.saturating_sub(omax),
            None => 0,
        };
        let max = match self.max {
            Some(smax) => Some(smax.saturating_sub(other.min)),
            None => None,
        };
        Self { min, max }
    }

    #[must_use]
    /// The products, saturating.
    pub const fn mul(self, other: Self) -> Self {
        let min = self.min.saturating_mul(other.min);
        let max = match (self.max, other.max) {
            (Some(a), Some(b)) => a.checked_mul(b),
            (Some(0), None) | (None, Some(0)) => Some(0),
            _ => None,
        };
        Self { min, max }
    }

    #[must_use]
    /// Element-wise minimum of two intervals (used for `Vec::truncate`).
    pub const fn min_bound(self, other: Self) -> Self {
        let min = if self.min < other.min {
            self.min
        } else {
            other.min
        };
        let max = match (self.max, other.max) {
            (Some(a), Some(b)) => Some(if a < b { a } else { b }),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        Self { min, max }
    }

    #[must_use]
    /// The least interval that covers both intervals.
    pub const fn join(self, other: Self) -> Self {
        let min = if self.min < other.min {
            self.min
        } else {
            other.min
        };
        let max = match (self.max, other.max) {
            (Some(a), Some(b)) => Some(if a > b { a } else { b }),
            _ => None,
        };
        Self { min, max }
    }

    #[must_use]
    /// The widening of `self` by `next`: a bound that grows becomes unbounded.
    pub const fn widen(self, next: Self) -> Self {
        let min = if next.min < self.min { 0 } else { self.min };
        let max = match (self.max, next.max) {
            (Some(a), Some(b)) if b <= a => Some(a),
            _ => None,
        };
        Self { min, max }
    }
}

/// Lightweight relational domain tracking the invariant between `len` and `capacity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LenCapRelation {
    /// Provably `len < capacity` (at least one spare slot exists).
    StrictlyLess,
    /// Provably `len <= capacity`.
    LessOrEqual,
    /// Provably `len == capacity` (buffer is full; next push grows!).
    Equal,
    /// No relational invariant known.
    Unknown,
}

impl LenCapRelation {
    #[must_use]
    /// The least relation that covers both relations.
    pub const fn join(self, other: Self) -> Self {
        use LenCapRelation::{Equal, LessOrEqual, StrictlyLess, Unknown};
        match (self, other) {
            (a, b) if a as u8 == b as u8 => a,
            (StrictlyLess | LessOrEqual, Equal)
            | (Equal | LessOrEqual, StrictlyLess)
            | (StrictlyLess | Equal, LessOrEqual) => LessOrEqual,
            _ => Unknown,
        }
    }
}
