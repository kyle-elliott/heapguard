//! Soundness of custom `Drop::drop` implementations and collection capacity tracking
//! (`Vec::insert`, `VecDeque::reserve`, dynamic `push_str`, `shrink_to_fit`), plus precision
//! for `VecDeque::clear` and no-op `shrink_to_fit`.
#![crate_type = "lib"]

use std::collections::VecDeque;

pub struct AllocGuard;

impl Drop for AllocGuard {
    fn drop(&mut self) {
        let _ = Box::new(1u64);
    }
}

pub struct PureGuard(pub u64);

impl Drop for PureGuard {
    fn drop(&mut self) {}
}

/// An allocation-free custom `Drop` stays allocation-free.
pub fn drop_pure_guard() {
    let _g = PureGuard(7);
}

/// Dropping a local with an allocating custom `Drop` reports the allocation.
pub fn drop_alloc_guard() {
    let _g = AllocGuard;
}

/// Dropping an `Option<AllocGuard>` reaches `AllocGuard::drop`.
pub fn drop_alloc_guard_in_option(opt: Option<AllocGuard>) {
    drop(opt);
}

/// Dropping an allocating guard only on the `Err` path is cold.
pub fn drop_alloc_guard_cold_err(ok: bool) -> Result<(), ()> {
    if ok {
        Ok(())
    } else {
        let _g = AllocGuard;
        Err(())
    }
}

/// `Vec::insert(0, x)` into an empty `Vec` allocates (must not treat index `0` as 0 elements).
pub fn vec_insert_zero_allocates() -> Vec<u64> {
    let mut v = Vec::new();
    v.insert(0, 42);
    v
}

/// `VecDeque::reserve(100)` exceeds capacity 16 (must not be treated as a single push).
pub fn vecdeque_reserve_exceeds_cap() -> VecDeque<u64> {
    let mut q = VecDeque::with_capacity(16);
    q.reserve(100);
    q
}

/// A dynamic `push_str` makes length unknown, so the following `push` may allocate.
pub fn push_after_dynamic_push_str(extra: &str) -> String {
    let mut s = String::with_capacity(4);
    s.push_str(extra);
    s.push('!');
    s
}

/// `shrink_to_fit` drops spare capacity, so the subsequent `push` may allocate.
pub fn push_after_shrink_to_fit() -> Vec<u64> {
    let mut v = Vec::with_capacity(16);
    v.push(1);
    v.shrink_to_fit();
    v.push(2);
    v
}

/// `VecDeque::clear` preserves capacity so subsequent pushes stay proven allocation-free.
pub fn vecdeque_clear_reuses_capacity() -> VecDeque<u64> {
    let mut q = VecDeque::with_capacity(4);
    q.push_back(1);
    q.push_front(2);
    q.clear();
    q.push_back(3);
    q
}

/// `shrink_to_fit` on an empty/full `Vec` or a ZST `Vec<()>` does not reallocate.
pub fn shrink_to_fit_when_full_and_zst() {
    let mut empty: Vec<u64> = Vec::new();
    empty.shrink_to_fit();
    let mut zst: Vec<()> = Vec::new();
    zst.push(());
    zst.shrink_to_fit();
}

/// Custom `Drop` impl with an extra lifetime parameter relative to the ADT (mirrors `brotli`'s
/// `BrotliState<A, B, C>`): must resolve `Drop::drop` impl args without panicking.
pub struct ExtraLifetimeDrop<A, B>(pub A, pub B);

impl<'unused, A, B> Drop for ExtraLifetimeDrop<A, B> {
    fn drop(&mut self) {}
}

pub fn drop_extra_lifetime_guard() {
    let _g = ExtraLifetimeDrop(1u8, 2u32);
}

/// A value whose destructor allocates.
pub struct Big(pub Vec<u8>);

impl Drop for Big {
    fn drop(&mut self) {
        let _ = format!("{}", self.0.len());
    }
}

/// Dropping a lock guard releases the lock: it never drops the value of the lock.
pub fn peek(m: &std::sync::Mutex<Big>) -> usize {
    let g = m.lock().unwrap();
    g.0.len()
}

/// Neither do the guards of a `RwLock`, the borrows of a `RefCell` and a `Weak` reference.
pub fn peek_other_guards(
    rw: &std::sync::RwLock<Big>,
    cell: &std::cell::RefCell<Big>,
    weak: std::sync::Weak<Big>,
) -> usize {
    let read = rw.read().unwrap().0.len();
    let write = rw.write().unwrap().0.len();
    let borrowed = cell.borrow().0.len();
    let borrowed_mut = cell.borrow_mut().0.len();
    read + write + borrowed + borrowed_mut + weak.strong_count()
}

/// The last `Arc` of a value drops it.
pub fn drop_shared(shared: std::sync::Arc<Big>) -> usize {
    shared.0.len()
}
