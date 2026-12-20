//! The abstract domain of one allocation: its kind, size and condition, and why a call stays
//! unresolved.

use serde::{Deserialize, Serialize};
use std::borrow::Cow;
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

impl AllocationKind {
    /// Priority rank used when deduplicating multiple effects at the same span or picking a
    /// function's primary witness: lower value wins (`Direct` > `Conditional` > `Reallocation` >
    /// `Transitive` > `Unknown` > `Deallocation`).
    #[must_use]
    pub const fn priority_rank(self) -> u8 {
        match self {
            Self::Direct => 0,
            Self::Conditional => 1,
            Self::Reallocation => 2,
            Self::Transitive => 3,
            Self::Unknown => 4,
            Self::Deallocation => 5,
        }
    }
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
    Symbolic(Cow<'static, str>),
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
            Self::Symbolic(expr) => Self::Symbolic(Cow::Owned(format!("{count} * ({expr})"))),
            Self::Unknown => Self::Unknown,
        }
    }

    /// Numeric `(min, max)` byte bounds for finite/interval sizes.
    const fn as_bounds(&self) -> Option<(u64, Option<u64>)> {
        match self {
            Self::Zero => Some((0, Some(0))),
            Self::Exact(n) => Some((*n, Some(*n))),
            Self::Interval { min, max } => Some((*min, *max)),
            Self::Symbolic(_) | Self::Unknown => None,
        }
    }

    /// The least size that covers both sizes.
    #[must_use]
    pub fn join(&self, other: &Self) -> Self {
        if self == other {
            return self.clone();
        }
        match (self.as_bounds(), other.as_bounds()) {
            (Some((a_min, a_max)), Some((b_min, b_max))) => Self::Interval {
                min: a_min.min(b_min),
                max: match (a_max, b_max) {
                    (Some(x), Some(y)) => Some(x.max(y)),
                    _ => None,
                },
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
    /// Depends on a condition of a generic function that a call through a function pointer or
    /// a `dyn` call reaches without its type arguments.
    UnresolvedGenericTarget,
    /// Depends on a condition of the summary of another crate's generic function that the call
    /// cannot instantiate with its arguments.
    UninstantiableCondition,
    /// Depends on more conditions than the analysis keeps for one function, or on a condition
    /// too large to keep.
    ConditionLimit,
    /// Depends on an unresolved function pointer call.
    UnresolvedFunctionPointer,
    /// Depends on an opaque external / FFI / missing-MIR function.
    OpaqueExternal,
    /// Foreign Function Interface call (`extern "C"` etc.).
    ForeignFunction,
    /// Upstream MIR was unavailable (fast mode).
    MissingMir,
    /// A function recurs on the call chain with larger generic arguments more often than the
    /// recursion limit of the walk (a polymorphic recursion).
    RecursionLimit,
    /// Inline assembly block whose heap effects cannot be analyzed statically.
    InlineAsm,
    /// Depends on the impl that a `dyn` call reaches, which a trait contract states may
    /// allocate.
    TraitContract,
    /// Generic or custom predicate text.
    Custom(Cow<'static, str>),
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
            Self::UnresolvedDynamicDispatch => UnresolvedReason::DynamicDispatch.label(),
            Self::UnresolvedGenericTarget => UnresolvedReason::GenericIndirectTarget.label(),
            Self::UninstantiableCondition => UnresolvedReason::UninstantiableCondition.label(),
            Self::ConditionLimit => UnresolvedReason::ConditionLimit.label(),
            Self::UnresolvedFunctionPointer => UnresolvedReason::FunctionPointer.label(),
            Self::OpaqueExternal => UnresolvedReason::OpaqueExternal.label(),
            Self::ForeignFunction => UnresolvedReason::ForeignFunction.label(),
            Self::MissingMir => UnresolvedReason::MissingMir.label(),
            Self::RecursionLimit => UnresolvedReason::RecursionLimit.label(),
            Self::InlineAsm => UnresolvedReason::InlineAsm.label(),
            Self::TraitContract => "trait contract",
            Self::Custom(s) => s.as_ref(),
            Self::Unknown => "unknown condition",
        }
    }
}

impl fmt::Display for AbstractPredicate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.short_label())
    }
}

/// Reason why a call target could not be resolved statically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UnresolvedReason {
    /// A call through `dyn Trait`.
    DynamicDispatch,
    /// A call through a function pointer or a `dyn` call that reaches a generic function without
    /// its type arguments: the conditions of that function are over its own type parameters,
    /// which the call does not give.
    GenericIndirectTarget,
    /// A condition of the summary of another crate's generic function that the call cannot
    /// instantiate with its arguments (a type that the summary cannot express, such as a trait
    /// object).
    UninstantiableCondition,
    /// More conditions than `--max-conditions` for one function, a condition too large to keep,
    /// or a cycle of calls whose conditions do not settle.
    ConditionLimit,
    /// A call through a function pointer.
    FunctionPointer,
    /// A foreign function without a body.
    ForeignFunction,
    /// An external call without a model or a body.
    OpaqueExternal,
    /// An upstream function whose MIR is not available.
    MissingMir,
    /// The callee is an instance of a function that recurs on the call chain with larger generic
    /// arguments more often than the recursion limit of the walk (a polymorphic recursion).
    RecursionLimit,
    /// Inline assembly.
    InlineAsm,
}

impl UnresolvedReason {
    /// The predicate that a witness shows for this reason.
    #[must_use]
    pub const fn to_predicate(self) -> AbstractPredicate {
        match self {
            Self::DynamicDispatch => AbstractPredicate::UnresolvedDynamicDispatch,
            Self::GenericIndirectTarget => AbstractPredicate::UnresolvedGenericTarget,
            Self::UninstantiableCondition => AbstractPredicate::UninstantiableCondition,
            Self::ConditionLimit => AbstractPredicate::ConditionLimit,
            Self::FunctionPointer => AbstractPredicate::UnresolvedFunctionPointer,
            Self::ForeignFunction => AbstractPredicate::ForeignFunction,
            Self::OpaqueExternal => AbstractPredicate::OpaqueExternal,
            Self::MissingMir => AbstractPredicate::MissingMir,
            Self::RecursionLimit => AbstractPredicate::RecursionLimit,
            Self::InlineAsm => AbstractPredicate::InlineAsm,
        }
    }

    /// The phrase that diagnostics show for this reason.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::DynamicDispatch => "unresolved dynamic dispatch",
            Self::GenericIndirectTarget => "generic target of an indirect call",
            Self::UninstantiableCondition => "condition that the call cannot instantiate",
            Self::ConditionLimit => "condition limit reached",
            Self::FunctionPointer => "unresolved function pointer",
            Self::ForeignFunction => "FFI boundary",
            Self::OpaqueExternal => "opaque external call",
            Self::MissingMir => "upstream MIR unavailable",
            Self::RecursionLimit => "polymorphic recursion limit reached",
            Self::InlineAsm => "inline assembly",
        }
    }
}

impl fmt::Display for UnresolvedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}
