//! Soundness of custom `Drop::drop` and collection capacity tracking (`Vec::insert`, `reserve`,
//! dynamic `push_str`, `shrink_to_fit`, runtime bounds: `with_capacity(n)` before `n` pushes),
//! plus precision for `VecDeque::clear`, no-op `shrink_to_fit` and drops of empty buffers.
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

/// `with_capacity(n)` covers the pushes of a loop over `0..n`.
pub fn capacity_covers_range_loop(n: usize) -> Vec<u32> {
    let mut v = Vec::with_capacity(n);
    for i in 0..n {
        v.push(i as u32);
    }
    v
}

/// `with_capacity(xs.len())` covers the pushes of a loop over `xs`.
pub fn capacity_covers_slice_loop(xs: &[u32]) -> Vec<u32> {
    let mut v = Vec::with_capacity(xs.len());
    for x in xs {
        v.push(*x);
    }
    v
}

/// `reserve(xs.len())` on a borrowed buffer covers the pushes of a loop over `xs`.
pub fn reserve_covers_slice_loop(buf: &mut Vec<u32>, xs: &[u32]) {
    buf.clear();
    buf.reserve(xs.len());
    for x in xs {
        buf.push(*x);
    }
}

/// The push after `n` pushes into `with_capacity(n)` may grow, and so may a loop over `0..n + 1`.
pub fn capacity_exceeded_by_one(n: usize) -> (Vec<u32>, Vec<u32>) {
    let mut v = Vec::with_capacity(n);
    for i in 0..n {
        v.push(i as u32);
    }
    v.push(0);
    let mut w = Vec::with_capacity(n);
    for i in 0..n + 1 {
        w.push(i as u32);
    }
    (v, w)
}

/// `n` grows between `with_capacity(n)` and the loop over `0..n`, so the pushes may grow.
pub fn capacity_count_reassigned_before_loop(mut n: usize) -> Vec<u32> {
    let mut v = Vec::with_capacity(n);
    n += 1;
    for i in 0..n {
        v.push(i as u32);
    }
    v
}

/// Two pushes for each item of `xs` exceed `with_capacity(xs.len())`.
pub fn capacity_exceeded_by_two_pushes_per_item(xs: &[u32]) -> Vec<u32> {
    let mut v = Vec::with_capacity(xs.len());
    for x in xs {
        v.push(*x);
        v.push(*x);
    }
    v
}

/// A `Vec::new()` that never grew has no buffer, so its drop frees nothing.
#[warn(heap_deallocation)]
pub fn never_pushed_drop_is_free() -> usize {
    let v: Vec<u32> = Vec::new();
    v.len()
}

/// A counted loop that replaces the buffer frees the previous one from its second iteration on.
#[warn(heap_deallocation)]
pub fn reassigned_in_counted_loop_drop_deallocates() -> usize {
    let mut v: Vec<u32> = Vec::new();
    for _ in 0..3 {
        v = Vec::with_capacity(10);
    }
    v.len()
}

/// After a push, the drop frees the buffer.
#[warn(heap_deallocation)]
pub fn pushed_drop_deallocates() -> usize {
    let mut v: Vec<u32> = Vec::new();
    v.push(1);
    v.len()
}
