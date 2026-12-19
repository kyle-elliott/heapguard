//! The hash and B-tree maps and sets run the `Hash`, `PartialEq` and `Ord` impls of their keys:
//! the models of `insert`, `reserve` and `collect` into a `HashMap` call them, and the comparison
//! closure of a lookup (`contains_key`) resolves under the bounds of a generic caller. In a
//! generic function they are conditions.
#![crate_type = "lib"]

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};

/// A key whose `Hash` and `Ord` allocate.
#[derive(PartialEq, Eq, PartialOrd)]
pub struct Key(pub u32);

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.to_string().hash(state);
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.to_string().cmp(&other.0.to_string())
    }
}

/// The table has room for the key: only its hash allocates.
pub fn insert_with_room() -> usize {
    let mut m = HashMap::with_capacity(4);
    m.insert(Key(1), 1u32);
    m.len()
}

/// @heapguard:alloc_free
/// Allocates itself; hashes and compares `k`.
pub fn insert_generic<K: Hash + Eq>(m: &mut HashMap<K, u32>, k: K) -> Option<u32> {
    m.insert(k, 1)
}

/// @heapguard:alloc_free
/// Allocates itself; compares `k` with the keys of the set.
pub fn btree_insert_generic<K: Ord>(s: &mut BTreeSet<K>, k: K) -> bool {
    s.insert(k)
}

/// @heapguard:alloc_free
/// Allocates itself; hashes the keys again into the new table.
pub fn reserve_generic<K: Hash + Eq>(s: &mut HashSet<K>) {
    s.reserve(8);
}

/// @heapguard:alloc_free
/// Allocates itself; hashes and compares the keys of the items.
pub fn collect_generic<K: Hash + Eq>(keys: Vec<K>) -> HashMap<K, u32> {
    keys.into_iter().map(|k| (k, 1)).collect()
}

/// @heapguard:alloc_free
/// Allocation-free if the hash and the comparison of `K` are; its `Key` instance allocates.
fn contains_generic<K: Hash + Eq>(m: &HashMap<K, u32>, k: &K) -> bool {
    m.contains_key(k)
}

/// The instance of `contains_generic`.
pub fn contains_key(m: &HashMap<Key, u32>) -> bool {
    contains_generic(m, &Key(1))
}
