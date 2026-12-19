//! kyle-elliott/heapguard#84: the witness of an allocation diagnostic leads to an allocation, a
//! hot one before a cold one, and a cold one before an unknown call on a hot path. The unknown
//! call stays the diagnostic of the call that makes it, and the `unknown_witness` of its callers.
#![crate_type = "lib"]

unsafe extern "C" {
    fn mystery() -> usize;
}

#[cold]
#[inline(never)]
fn slow(n: usize) -> usize {
    vec![0u8; n].len()
}

/// Allocates only in the `#[cold]` function and calls the foreign function on its hot path.
pub fn helper(n: usize) -> usize {
    if n > 1000 {
        return slow(n);
    }
    unsafe { mystery() }
}

/// A cold allocation, whose witness runs through `slow`.
pub fn top(n: usize) -> usize {
    helper(n)
}

/// Only the foreign call: the call of `only_unknown` is unknown.
pub fn only_unknown() -> usize {
    unsafe { mystery() }
}

pub fn calls_only_unknown() -> usize {
    only_unknown()
}

/// A hot allocation besides the cold one and the foreign call: the witness is the hot one.
pub fn hot_alloc(n: usize) -> usize {
    if n > 1000 {
        return slow(n);
    }
    *Box::new(n) + unsafe { mystery() }
}

pub fn calls_hot_alloc(n: usize) -> usize {
    hot_alloc(n)
}
