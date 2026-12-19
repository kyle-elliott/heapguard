//! The panics of the pure functions of `core` and `std` that check their arguments or their
//! state: a chunk or a window of size zero, a split or a copy past the end, a radix out of
//! `2..=36`, the logarithm of zero, the square root of a negative number, the bounds of `clamp`,
//! an overflowing `Duration` or point in time, a `RefCell` that is borrowed, a step of zero, an
//! alignment that is no power of two, a comparison that is no total order (`sort_unstable`). Their
//! purity specs tell only that they never use the heap. The call decides the panics of an atomic
//! ordering and of the index of a slice or a string by a range.

use super::TyPattern::{Adt, Any, Prim, Slice, Str};
use super::{Model, ModelSpec, ModelTarget, NamePattern, impl_of, impl_with, inherent, item};
use crate::effects::ExtendedEffects;

/// A call that panics when its arguments or its state fail its check.
const PANIC: Model = Model::Extended(ExtendedEffects::PANIC);

/// The parsing in a radix and the logarithms of each primitive integer type of `types`: the radix
/// must be in `2..=36`, the argument of a logarithm positive.
macro_rules! integer_panics {
    ($($ty:literal),*) => {
        [$(
            inherent(Prim($ty), "from_str_radix", PANIC),
            inherent(Prim($ty), "ilog", PANIC),
            inherent(Prim($ty), "ilog2", PANIC),
            inherent(Prim($ty), "ilog10", PANIC),
        )*]
    };
}

/// The panics of the parsing in a radix and of the logarithms of the integer types.
pub(super) const INTEGER_PANIC_SPECS: &[ModelSpec] = &integer_panics!(
    "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize"
);

/// The panics of the other pure functions; the square root of a negative signed integer.
pub(super) const CORE_PANIC_SPECS: &[ModelSpec] = &[
    inherent(Slice(&Any), "chunks", PANIC),
    inherent(Slice(&Any), "chunks_mut", PANIC),
    inherent(Slice(&Any), "chunks_exact", PANIC),
    inherent(Slice(&Any), "chunks_exact_mut", PANIC),
    inherent(Slice(&Any), "rchunks", PANIC),
    inherent(Slice(&Any), "rchunks_mut", PANIC),
    inherent(Slice(&Any), "rchunks_exact", PANIC),
    inherent(Slice(&Any), "rchunks_exact_mut", PANIC),
    inherent(Slice(&Any), "windows", PANIC),
    inherent(Slice(&Any), "split_at", PANIC),
    inherent(Slice(&Any), "split_at_mut", PANIC),
    inherent(Slice(&Any), "copy_from_slice", PANIC),
    inherent(Slice(&Any), "clone_from_slice", PANIC),
    inherent(Slice(&Any), "copy_within", PANIC),
    inherent(Slice(&Any), "swap_with_slice", PANIC),
    inherent(Slice(&Any), "rotate_left", PANIC),
    inherent(Slice(&Any), "rotate_right", PANIC),
    inherent(Slice(&Any), "select_nth_unstable", PANIC),
    inherent(Slice(&Any), "sort_unstable", PANIC),
    inherent(Str, "split_at", PANIC),
    inherent(Str, "split_at_mut", PANIC),
    inherent(Prim("char"), "to_digit", PANIC),
    inherent(Prim("char"), "is_digit", PANIC),
    inherent(Prim("char"), "from_digit", PANIC),
    inherent(Prim("char"), "encode_utf8", PANIC),
    inherent(Prim("char"), "encode_utf16", PANIC),
    inherent(Prim("i8"), "isqrt", PANIC),
    inherent(Prim("i16"), "isqrt", PANIC),
    inherent(Prim("i32"), "isqrt", PANIC),
    inherent(Prim("i64"), "isqrt", PANIC),
    inherent(Prim("i128"), "isqrt", PANIC),
    inherent(Prim("isize"), "isqrt", PANIC),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core::num",
            name: NamePattern::Prefix("strict_"),
        },
        PANIC,
    ),
    impl_of("std::cmp::Ord", "clamp", Any, PANIC),
    inherent(Prim("f32"), "clamp", PANIC),
    inherent(Prim("f64"), "clamp", PANIC),
    item("std::time::Duration::new", PANIC),
    item("std::time::Duration::from_secs_f32", PANIC),
    item("std::time::Duration::from_secs_f64", PANIC),
    item("std::time::Duration::mul_f32", PANIC),
    item("std::time::Duration::mul_f64", PANIC),
    item("std::time::Duration::div_f32", PANIC),
    item("std::time::Duration::div_f64", PANIC),
    impl_of("std::ops::Add", "add", Adt("std::time::Duration"), PANIC),
    impl_of("std::ops::Sub", "sub", Adt("std::time::Duration"), PANIC),
    impl_of("std::ops::Mul", "mul", Adt("std::time::Duration"), PANIC),
    impl_of("std::ops::Div", "div", Adt("std::time::Duration"), PANIC),
    impl_of(
        "std::ops::AddAssign",
        "add_assign",
        Adt("std::time::Duration"),
        PANIC,
    ),
    impl_of(
        "std::ops::SubAssign",
        "sub_assign",
        Adt("std::time::Duration"),
        PANIC,
    ),
    impl_of(
        "std::ops::MulAssign",
        "mul_assign",
        Adt("std::time::Duration"),
        PANIC,
    ),
    impl_of(
        "std::ops::DivAssign",
        "div_assign",
        Adt("std::time::Duration"),
        PANIC,
    ),
    impl_with(
        "std::ops::Mul",
        "mul",
        Prim("u32"),
        &[Adt("std::time::Duration")],
        PANIC,
    ),
    impl_of("std::iter::Sum", "sum", Adt("std::time::Duration"), PANIC),
    // A point in time that the type cannot hold; the difference of two `Instant`s saturates.
    impl_with(
        "std::ops::Add",
        "add",
        Adt("std::time::Instant"),
        &[Adt("std::time::Duration")],
        PANIC,
    ),
    impl_with(
        "std::ops::Sub",
        "sub",
        Adt("std::time::Instant"),
        &[Adt("std::time::Duration")],
        PANIC,
    ),
    impl_with(
        "std::ops::AddAssign",
        "add_assign",
        Adt("std::time::Instant"),
        &[Adt("std::time::Duration")],
        PANIC,
    ),
    impl_with(
        "std::ops::SubAssign",
        "sub_assign",
        Adt("std::time::Instant"),
        &[Adt("std::time::Duration")],
        PANIC,
    ),
    impl_with(
        "std::ops::Add",
        "add",
        Adt("std::time::SystemTime"),
        &[Adt("std::time::Duration")],
        PANIC,
    ),
    impl_with(
        "std::ops::Sub",
        "sub",
        Adt("std::time::SystemTime"),
        &[Adt("std::time::Duration")],
        PANIC,
    ),
    impl_with(
        "std::ops::AddAssign",
        "add_assign",
        Adt("std::time::SystemTime"),
        &[Adt("std::time::Duration")],
        PANIC,
    ),
    impl_with(
        "std::ops::SubAssign",
        "sub_assign",
        Adt("std::time::SystemTime"),
        &[Adt("std::time::Duration")],
        PANIC,
    ),
    // A `RefCell` that is borrowed mutably, or at all for a mutable borrow.
    item("std::cell::RefCell::borrow", PANIC),
    item("std::cell::RefCell::borrow_mut", PANIC),
    item("std::cell::RefCell::replace", PANIC),
    item("std::cell::RefCell::replace_with", PANIC),
    item("std::cell::RefCell::swap", PANIC),
    item("std::cell::RefCell::take", PANIC),
    impl_of(
        "std::clone::Clone",
        "clone",
        Adt("std::cell::RefCell"),
        PANIC,
    ),
    impl_of(
        "std::cmp::PartialEq",
        "eq",
        Adt("std::cell::RefCell"),
        PANIC,
    ),
    impl_of(
        "std::cmp::PartialEq",
        "ne",
        Adt("std::cell::RefCell"),
        PANIC,
    ),
    impl_of(
        "std::cmp::PartialOrd",
        "partial_cmp",
        Adt("std::cell::RefCell"),
        PANIC,
    ),
    impl_of(
        "std::cmp::PartialOrd",
        "lt",
        Adt("std::cell::RefCell"),
        PANIC,
    ),
    impl_of(
        "std::cmp::PartialOrd",
        "le",
        Adt("std::cell::RefCell"),
        PANIC,
    ),
    impl_of(
        "std::cmp::PartialOrd",
        "gt",
        Adt("std::cell::RefCell"),
        PANIC,
    ),
    impl_of(
        "std::cmp::PartialOrd",
        "ge",
        Adt("std::cell::RefCell"),
        PANIC,
    ),
    impl_of("std::cmp::Ord", "cmp", Adt("std::cell::RefCell"), PANIC),
    item("std::iter::Iterator::step_by", PANIC),
    ModelSpec::new(
        ModelTarget::Named {
            scope: "core::ptr",
            name: NamePattern::Exact("align_offset"),
        },
        PANIC,
    ),
];
