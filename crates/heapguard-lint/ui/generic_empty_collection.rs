//! kyle-elliott/heapguard#81: an empty collection of a type parameter (`Vec::new()`,
//! `VecDeque::new()`) has no buffer, so its first growth allocates unless the element is
//! zero-sized. The size of a type parameter is unknown, so the polymorphic body may allocate; an
//! instance with a zero-sized element does not.
#![crate_type = "lib"]

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

/// The first push into an empty `Vec<T>` allocates.
pub fn push_new<T>(t: T) -> Vec<T> {
    let mut v = Vec::new();
    v.push(t);
    v
}

/// So does an insert.
pub fn insert_new<T>(t: T) -> Vec<T> {
    let mut v = Vec::new();
    v.insert(0, t);
    v
}

/// So does a reserve.
pub fn reserve_new<T>() -> Vec<T> {
    let mut v = Vec::new();
    v.reserve(1);
    v
}

/// So does a copy of a slice.
pub fn extend_from_slice_new<T: Clone>(items: &[T]) -> Vec<T> {
    let mut v = Vec::new();
    v.extend_from_slice(items);
    v
}

/// So does the first push into an empty `VecDeque<T>`.
pub fn push_back_new<T>(t: T) -> VecDeque<T> {
    let mut q = VecDeque::new();
    q.push_back(t);
    q
}

/// A `String` holds bytes whatever the type parameters.
pub fn string_new<T>(_t: &T) -> String {
    let mut s = String::new();
    s.push('a');
    s
}

/// A hash table allocates its control bytes even for zero-sized entries.
pub fn map_new<K: Hash + Eq, V: Copy>(k: K, v: V) -> HashMap<K, V> {
    let mut m = HashMap::new();
    m.insert(k, v);
    m
}

/// The instance of `u32` elements allocates.
pub fn push_new_u32() -> Vec<u32> {
    push_new(1)
}

/// The instance of zero-sized elements never allocates.
pub fn push_new_unit() -> Vec<()> {
    push_new(())
}
