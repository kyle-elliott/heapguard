//! The abstract domain of one allocation: its kind, size, condition and multiplicity, and why a
//! call stays unresolved.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Classification of an allocation site or expression effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AllocationKind {
    /// Direct unconditional heap allocation (e.g., `Box::new(42u64)`).
    Direct,
    /// Conditional allocation (e.g., `Vec::push` when capacity exhausted, `String::clone` when non-empty).
    Conditional,
    /// Allocation inherited transitively through one or more callee edges.
    Transitive,
    /// Heap reallocation / growth.
    Reallocation,
    /// Heap deallocation (e.g., `dealloc` or destructor drop glue).
    Deallocation,
    /// Unknown effect (e.g., dynamic dispatch, opaque external function, missing MIR).
    Unknown,
}

/// Abstract representation of an allocation's byte size.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AbstractSize {
    /// Zero-sized allocation (no allocator call needed in Rust).
    Zero,
    /// Statically known exact byte size.
    Exact(u64),
    /// Bounded or lower-bounded byte size interval.
    Interval {
        /// The fewest bytes.
        min: u64,
        /// The most bytes, when they are bounded.
        max: Option<u64>,
    },
    /// Symbolic size expression (e.g., `n * 8`, `capacity * sizeof(Operand)`).
    Symbolic(String),
    /// Unknown byte size.
    #[default]
    Unknown,
}

impl AbstractSize {
    /// `Zero` for no bytes, else `Exact`.
    #[must_use]
    pub const fn from_bytes(bytes: u64) -> Self {
        if bytes == 0 {
            Self::Zero
        } else {
            Self::Exact(bytes)
        }
    }

    /// The size of `count` copies.
    #[must_use]
    pub fn mul_const(&self, count: u64) -> Self {
        if count == 0 {
            return Self::Zero;
        }
        match self {
            Self::Zero => Self::Zero,
            Self::Exact(b) => b.checked_mul(count).map_or(Self::Unknown, Self::from_bytes),
            Self::Interval { min, max } => Self::Interval {
                min: min.saturating_mul(count),
                max: max.and_then(|m| m.checked_mul(count)),
            },
            Self::Symbolic(expr) => Self::Symbolic(format!("{count} * ({expr})")),
            Self::Unknown => Self::Unknown,
        }
    }

    /// The least size that covers both sizes.
    #[must_use]
    pub fn join(&self, other: &Self) -> Self {
        if self == other {
            return self.clone();
        }
        match (self, other) {
            (Self::Zero, Self::Exact(b)) | (Self::Exact(b), Self::Zero) => Self::Interval {
                min: 0,
                max: Some(*b),
            },
            (Self::Exact(a), Self::Exact(b)) => Self::Interval {
                min: (*a).min(*b),
                max: Some((*a).max(*b)),
            },
            (Self::Interval { min: a1, max: b1 }, Self::Interval { min: a2, max: b2 }) => {
                Self::Interval {
                    min: (*a1).min(*a2),
                    max: match (b1, b2) {
                        (Some(x), Some(y)) => Some((*x).max(*y)),
                        _ => None,
                    },
                }
            }
            (Self::Exact(a), Self::Interval { min, max })
            | (Self::Interval { min, max }, Self::Exact(a)) => Self::Interval {
                min: (*a).min(*min),
                max: max.map(|m| m.max(*a)),
            },
            _ => Self::Unknown,
        }
    }
}

impl fmt::Display for AbstractSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Zero => f.write_str("0 bytes"),
            Self::Exact(1) => f.write_str("1 byte"),
            Self::Exact(n) => write!(f, "{n} bytes"),
            Self::Interval {
                min,
                max: Some(max),
            } => write!(f, "{min}..={max} bytes"),
            Self::Interval { min, max: None } => write!(f, ">={min} bytes"),
            Self::Symbolic(expr) => write!(f, "symbolic ({expr})"),
            Self::Unknown => f.write_str("unknown size"),
        }
    }
}

/// Abstract predicate describing the condition under which an allocation occurs.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AbstractPredicate {
    /// Unconditionally triggers an allocation.
    Always,
    /// Provably never triggers an allocation.
    Never,
    /// Collection buffer growth when `len == capacity` or `len + additional > capacity`.
    CapacityExhausted,
    /// Allocates when the collection/string/slice is non-empty.
    NonEmptyInput,
    /// Allocates when the requested capacity argument is greater than zero.
    NonZeroCapacity,
    /// `Cow::Borrowed` variant converted to owned.
    BorrowedVariant,
    /// Depends on the iterator's length/hint.
    IteratorDependent,
    /// Depends on runtime input (e.g., formatting, hashing, dynamic string length).
    InputDependent,
    /// Depends on an unresolved dynamic dispatch (`dyn Trait`).
    UnresolvedDynamicDispatch,
    /// Depends on the implementation of a trait method for a type parameter (a call in a generic
    /// body that only a monomorphized instance resolves).
    UnresolvedTypeParameter,
    /// Depends on an unresolved function pointer call.
    UnresolvedFunctionPointer,
    /// Depends on an opaque external / FFI / missing-MIR function.
    OpaqueExternal,
    /// Foreign Function Interface call (`extern "C"` etc.).
    ForeignFunction,
    /// Upstream MIR was unavailable (fast mode).
    MissingMir,
    /// Generic or custom predicate text.
    Custom(String),
    /// Unknown condition.
    #[default]
    Unknown,
}

impl AbstractPredicate {
    /// Short human-readable reason phrase matching HeapGuard diagnostic style.
    #[must_use]
    pub fn short_label(&self) -> &str {
        match self {
            Self::Always => "unconditional",
            Self::Never => "never",
            Self::CapacityExhausted => "capacity exhausted",
            Self::NonEmptyInput | Self::InputDependent => "input-dependent",
            Self::NonZeroCapacity => "capacity > 0",
            Self::BorrowedVariant => "borrowed variant",
            Self::IteratorDependent => "iterator-dependent",
            Self::UnresolvedDynamicDispatch => "unresolved dynamic dispatch",
            Self::UnresolvedTypeParameter => "trait method of a type parameter",
            Self::UnresolvedFunctionPointer => "unresolved function pointer",
            Self::OpaqueExternal => "opaque external call",
            Self::ForeignFunction => "FFI boundary",
            Self::MissingMir => "upstream MIR unavailable",
            Self::Custom(s) => s.as_str(),
            Self::Unknown => "unknown condition",
        }
    }
}

impl fmt::Display for AbstractPredicate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.short_label())
    }
}

/// Abstract allocation multiplicity (how many allocator calls may execute).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AbstractCount {
    /// No allocation.
    Zero,
    #[default]
    /// Exactly one allocation.
    One,
    /// Between `min` and `max` allocations.
    Bounded {
        /// The fewest allocations.
        min: u64,
        /// The most allocations.
        max: u64,
    },
    /// Any number of allocations.
    Unbounded,
}

impl fmt::Display for AbstractCount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Zero => f.write_str("0"),
            Self::One => f.write_str("1"),
            Self::Bounded { min, max } if min == max => write!(f, "{min}"),
            Self::Bounded { min, max } => write!(f, "{min}..={max}"),
            Self::Unbounded => f.write_str("unbounded"),
        }
    }
}

/// Reason why a call target could not be resolved statically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UnresolvedReason {
    /// A call through `dyn Trait`.
    DynamicDispatch,
    /// A trait method of a type parameter in a polymorphic body.
    TypeParameter,
    /// A call through a function pointer.
    FunctionPointer,
    /// A foreign function without a body.
    ForeignFunction,
    /// An external call without a model or a body.
    OpaqueExternal,
    /// An upstream function whose MIR is not available.
    MissingMir,
    /// The call lies beyond the depth limit of the walk.
    RecursionDepthLimit,
    /// Inline assembly.
    InlineAsm,
}

impl UnresolvedReason {
    /// The predicate that a witness shows for this reason.
    #[must_use]
    pub const fn to_predicate(self) -> AbstractPredicate {
        match self {
            Self::DynamicDispatch => AbstractPredicate::UnresolvedDynamicDispatch,
            Self::TypeParameter => AbstractPredicate::UnresolvedTypeParameter,
            Self::FunctionPointer => AbstractPredicate::UnresolvedFunctionPointer,
            Self::ForeignFunction => AbstractPredicate::ForeignFunction,
            Self::OpaqueExternal => AbstractPredicate::OpaqueExternal,
            Self::MissingMir => AbstractPredicate::MissingMir,
            Self::RecursionDepthLimit | Self::InlineAsm => AbstractPredicate::Unknown,
        }
    }

    /// The phrase that diagnostics show for this reason.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::DynamicDispatch => "unresolved dynamic dispatch",
            Self::TypeParameter => "trait method of a type parameter",
            Self::FunctionPointer => "unresolved function pointer",
            Self::ForeignFunction => "FFI boundary",
            Self::OpaqueExternal => "opaque external call",
            Self::MissingMir => "upstream MIR unavailable",
            Self::RecursionDepthLimit => "call depth limit reached",
            Self::InlineAsm => "inline assembly",
        }
    }
}

impl fmt::Display for UnresolvedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}
