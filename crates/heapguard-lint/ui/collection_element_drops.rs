//! kyle-elliott/heapguard#96: a call that removes elements of a collection (`clear`, `truncate`,
//! the entries of `HashMap::clear`) or drops the key that `insert` gets for a key of the map runs
//! the drop of the element type: its destructor, the free of the heap memory that it owns, and in
//! a generic function the condition `drop(T)`. A type without drop glue (`u8`, a `T: Copy`) adds
//! nothing.
#![crate_type = "lib"]

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hash;

/// A type whose `Drop` allocates.
pub struct Noisy;

impl Drop for Noisy {
    fn drop(&mut self) {
        std::hint::black_box(vec![1u8; 8]);
    }
}

/// Drops each element.
pub fn clear_noisy(v: &mut Vec<Noisy>) {
    v.clear();
}

/// Drops the elements past the new length.
pub fn truncate_noisy(v: &mut Vec<Noisy>) {
    v.truncate(1);
}

/// The caller drops the element that `pop` returns.
pub fn pop_noisy(v: &mut Vec<Noisy>) {
    v.pop();
}

/// Drops each element of a `VecDeque`.
pub fn clear_deque(q: &mut VecDeque<Noisy>) {
    q.clear();
}

/// Drops the elements of a `VecDeque` past the new length.
pub fn truncate_deque(q: &mut VecDeque<Noisy>) {
    q.truncate(1);
}

/// Drops the entries of a `HashMap`, whose values are the second type argument.
pub fn clear_map(m: &mut HashMap<u32, Noisy>) {
    m.clear();
}

/// Frees the strings.
#[warn(heap_deallocation)]
pub fn clear_strings(v: &mut Vec<String>) {
    v.clear();
}

/// @heapguard:alloc_free
/// Bytes have no drop glue: allocation-free, and nothing to free.
#[warn(heap_deallocation)]
pub fn clear_bytes(v: &mut Vec<u8>, s: &mut String) {
    v.clear();
    s.clear();
}

/// @heapguard:alloc_free
/// Allocation-free if `drop(T)` is; its `Noisy` instance allocates.
fn clear_generic<T>(v: &mut Vec<T>) {
    v.clear();
}

/// @heapguard:alloc_free
/// Allocation-free if `drop(K)` and `drop(V)` are; its `<u32, Noisy>` instance allocates.
fn clear_map_generic<K, V>(m: &mut HashMap<K, V>) {
    m.clear();
}

/// @heapguard:alloc_free
/// Allocates itself, and drops `x` when the set has it: `drop(T)` is among its conditions.
pub fn insert_generic<T: Hash + Eq>(s: &mut HashSet<T>, x: T) -> bool {
    s.insert(x)
}

/// @heapguard:alloc_free
/// A `Copy` element has no drop glue: no condition, and it holds.
fn truncate_copy<T: Copy>(v: &mut Vec<T>) {
    v.truncate(1);
}

/// The instances of the generic functions.
pub fn instances(v: &mut Vec<Noisy>, m: &mut HashMap<u32, Noisy>, b: &mut Vec<u64>) {
    clear_generic(v);
    clear_map_generic(m);
    truncate_copy(b);
}
