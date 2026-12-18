//! kyle-elliott/heapguard#48: the drop of a value whose destructor depends on a type parameter in
//! a generic body runs the `Drop` of the instance's type, so it is an unknown of the type
//! parameter, which each instance resolves. A type that the typing environment proves `Copy`
//! needs no drop.
#![crate_type = "lib"]

/// Drops `x` through `mem::drop`.
pub fn drop_it<T>(x: T) {
    drop(x)
}

/// Drops `x` at the end of its scope.
pub fn end_of_scope<T>(x: T) -> usize {
    let _keep = x;
    0
}

/// Drops the value of an `Option`.
pub fn drop_option<T>(x: Option<T>) {
    drop(x)
}

/// Drops the first field of a tuple.
pub fn drop_tuple<T>(x: (T, u8)) -> u8 {
    x.1
}

/// Drops the elements of a `Vec` and frees its buffer.
pub fn drop_vec<T>(v: Vec<T>) -> usize {
    v.len()
}

/// A `Copy` type needs no drop: no effect.
#[allow(dropping_copy_types)]
pub fn drop_copy<T: Copy>(x: T) {
    drop(x)
}

/// The elements of a `Vec` of a `Copy` type need no drop: only the buffer is freed.
pub fn drop_copy_vec<T: Copy>(v: Vec<T>) -> usize {
    v.len()
}

/// Calls `drop_it` with a `Copy` type: the facts of this caller hold in the call.
pub fn drop_copy_through<T: Copy>(x: T) {
    drop_it(x)
}

/// Resolves the drop of `u32`, which does nothing.
pub fn drop_u32() {
    drop_it(0u32)
}

/// A type whose `Drop` allocates.
pub struct Noisy;

impl Drop for Noisy {
    fn drop(&mut self) {
        std::hint::black_box(vec![1u8; 8]);
    }
}

/// Resolves the drop of `Noisy`, which allocates.
pub fn drop_noisy() {
    drop_it(Noisy)
}
