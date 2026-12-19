//! `Vec::extend`, `Iterator::collect` and `FromIterator::from_iter` drop the iterator that they
//! consume after its last step, with the items that it did not yield, and `collect` into a
//! `String` drops each item after it appends its bytes. In a generic function these drops are
//! conditions (`drop(I)`), and so is the step of the iterator of an `I: IntoIterator`.
#![crate_type = "lib"]

/// A type whose `Drop` allocates.
pub struct Noisy;

impl Drop for Noisy {
    fn drop(&mut self) {
        std::hint::black_box(vec![1u8; 8]);
    }
}

/// Drops the elements of `w` past the first.
pub fn extend_take(v: &mut Vec<Noisy>, w: Vec<Noisy>) {
    v.extend(w.into_iter().take(1));
}

/// Drops the elements of `w` past the first, in place.
pub fn collect_take(w: Vec<Noisy>) -> Vec<Noisy> {
    w.into_iter().take(1).collect()
}

/// Drops the elements of `w` past the first.
pub fn from_iter_take(w: Vec<Noisy>) -> Vec<Noisy> {
    Vec::from_iter(w.into_iter().take(1))
}

/// @heapguard:alloc_free
/// Allocates itself; drops `i`.
pub fn collect_generic<I: Iterator<Item = u8>>(i: I) -> Vec<u8> {
    i.collect()
}

/// @heapguard:alloc_free
/// Allocates itself; steps and drops the iterator of `i`.
pub fn extend_generic<I: IntoIterator<Item = u8>>(v: &mut Vec<u8>, i: I) {
    v.extend(i);
}

/// @heapguard:alloc_free
/// Allocates itself; drops `i` and each of its items.
pub fn concat_generic<I: Iterator>(i: I) -> String
where
    String: FromIterator<I::Item>,
{
    i.collect()
}
