//! Direct allocations of `Box`, `Vec`, `String`, `Arc` and the allocator.

use std::sync::Arc;

fn direct_box_u64() -> Box<u64> {
    Box::new(42u64)
}

fn direct_box_zst() -> Box<()> {
    Box::new(())
}

fn vec_empty_and_zero_cap() {
    let _v1: Vec<u64> = Vec::new();
    let _v2: Vec<u64> = Vec::with_capacity(0);
}

fn vec_const_capacity() -> Vec<u64> {
    Vec::with_capacity(16)
}

fn arc_new_and_clone() -> Arc<u64> {
    let a = Arc::new(10u64);
    let b = Arc::clone(&a);
    b
}

fn main() {
    let _ = direct_box_u64();
    let _ = direct_box_zst();
    vec_empty_and_zero_cap();
    let _ = vec_const_capacity();
    let _ = arc_new_and_clone();
}
