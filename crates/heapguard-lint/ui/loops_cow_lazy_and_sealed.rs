//! Soundness and precision for counted loops (nested loops, conditional `clear`, branch bounds,
//! bounded adapters), `Unknown` propagation through deallocating callees, `LazyLock`,
//! `OnceLock` and `Once` initializers, `Cow` precision, and transitively sealed traits.
#![crate_type = "lib"]
#![feature(once_cell_try, vec_push_within_capacity)]

use std::borrow::Cow;
use std::sync::{LazyLock, Once, OnceLock};

/// Nested counted loops must not collapse to only the outer trip count.
pub fn nested_loop_exceeds_capacity() -> Vec<u64> {
    let mut v = Vec::with_capacity(4);
    for _ in 0..4u64 {
        for _ in 0..10u64 {
            v.push(1);
        }
    }
    v
}

/// Conditional `v.clear()` inside a counted loop must not be flattened unconditionally.
pub fn conditional_clear_in_loop() -> Vec<u64> {
    let mut v = Vec::with_capacity(4);
    for i in 0..10u64 {
        if i == 999 {
            v.clear();
        }
        v.push(i);
    }
    v
}

/// A branch-assigned range bound must not be treated as the last-seen branch constant.
pub fn branch_bound_loop(flag: bool) -> Vec<u64> {
    let end = if flag { 100u64 } else { 2 };
    let mut v = Vec::with_capacity(4);
    for i in 0..end {
        v.push(i);
    }
    v
}

/// Bounded iterator adapters (`take`, `rev`) keep pushes within preallocated capacity.
pub fn bounded_loop_adapters_free(slice: &[u64]) -> Vec<u64> {
    let mut v = Vec::with_capacity(8);
    for &x in slice.iter().take(4) {
        v.push(x);
    }
    for i in (0..4u64).rev() {
        v.push(i);
    }
    v
}

/// A `next` of the user's trait, unlike `Iterator::next`, may yield past the end of the range:
/// the loop has no trip count, and its pushes may exceed the capacity.
pub trait Advance {
    fn next(&mut self) -> Option<u64>;
}

impl Advance for std::ops::Range<u64> {
    fn next(&mut self) -> Option<u64> {
        if self.end >= 100 {
            return None;
        }
        self.end += 1;
        Some(self.end)
    }
}

pub fn user_next_has_no_trip_count() -> Vec<u64> {
    let mut v = Vec::with_capacity(8);
    let mut r = 0..3u64;
    while let Some(x) = Advance::next(&mut r) {
        v.push(x);
    }
    v
}

pub trait OpenHook {
    fn run(&self);
}

fn drops_box_and_calls_dyn(b: Box<u64>, h: &dyn OpenHook) {
    h.run();
    drop(b);
}

/// Callee drops a `Box` AND has an unresolved `dyn` call: caller must still report `Unknown`.
pub fn caller_of_drop_and_dyn(b: Box<u64>, h: &dyn OpenHook) {
    drops_box_and_calls_dyn(b, h);
}

fn add_one(x: u64) -> u64 {
    x + 1
}

fn make_box(x: u64) -> Box<u64> {
    Box::new(x)
}

static LAZY_PURE: LazyLock<fn(u64) -> u64> = LazyLock::new(|| add_one);
static LAZY_ALLOC: LazyLock<fn(u64) -> Box<u64>> = LazyLock::new(|| make_box);

/// Closed `static LazyLock<fn(..)>` returning a pure fn resolves as allocation-free.
pub fn call_lazy_pure(x: u64) -> u64 {
    (*LAZY_PURE)(x)
}

/// Closed `static LazyLock<fn(..)>` returning an allocating fn resolves transitively.
pub fn call_lazy_alloc(x: u64) -> Box<u64> {
    (*LAZY_ALLOC)(x)
}

static TRY_ONCE: OnceLock<fn(u64) -> u64> = OnceLock::new();

pub fn init_try_once_unknown(f: fn(u64) -> u64) {
    let _ = TRY_ONCE.get_or_try_init(|| Ok::<_, ()>(f));
}

/// `OnceLock::get_or_try_init` with an unknown `fn` poisons the static cleanly.
pub fn call_try_once(x: u64) -> u64 {
    TRY_ONCE.get().map_or(0, |f| f(x))
}

#[derive(Clone)]
pub struct Small(pub u64);

/// `Cow::Borrowed` over a stack `Clone` type, `""`, or `&[()]` does not allocate.
pub fn cow_copy_empty_and_zst(s: &Small) -> (Small, String, Vec<()>) {
    (
        Cow::Borrowed(s).into_owned(),
        Cow::Borrowed("").into_owned(),
        Cow::Borrowed(&[(), ()][..]).into_owned(),
    )
}

/// `Cow::Borrowed(&String)::into_owned` still walks `String::clone` and reports allocation.
pub fn cow_borrowed_string_allocates(s: &String) -> String {
    Cow::Borrowed(s).into_owned()
}

mod private {
    pub trait Sealed {}
}

pub trait Mid: private::Sealed {}

pub trait Sub: Mid {
    fn value(&self) -> u64;
}

pub struct Leaf;
impl private::Sealed for Leaf {}
impl Mid for Leaf {}
impl Sub for Leaf {
    fn value(&self) -> u64 {
        7
    }
}

/// Transitively sealed trait `Sub: Mid: private::Sealed` is closed by CHA.
pub fn call_transitively_sealed(s: &dyn Sub) -> u64 {
    s.value()
}

pub struct LazyBox {
    n: u64,
    cell: OnceLock<Box<u64>>,
}

impl LazyBox {
    /// The initializer of `OnceLock::get_or_init` runs in the caller, which allocates.
    pub fn get(&self) -> u64 {
        **self.cell.get_or_init(|| Box::new(self.n))
    }
}

static TABLE: LazyLock<Vec<u64>> = LazyLock::new(|| vec![1, 2, 3]);

/// The deref of a `static LazyLock` runs the initializer of that `static`.
pub fn lazy_table_len() -> usize {
    TABLE.len()
}

static START: Once = Once::new();

/// `Once::call_once` runs its closure in the caller.
pub fn once_leaks_box() {
    START.call_once(|| std::mem::forget(Box::new(1u8)));
}

/// `push_within_capacity` in a counted loop fills the buffer up to its capacity: the push after
/// the loop grows it.
pub fn push_after_loop_within_capacity() -> Vec<u8> {
    let mut v = Vec::with_capacity(2);
    for i in 0..2u8 {
        let _ = v.push_within_capacity(i);
    }
    v.push(9);
    v
}
