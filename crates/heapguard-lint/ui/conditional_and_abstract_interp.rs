//! Conditional allocations that the abstract interpreter proves or refines.

use std::borrow::Cow;

fn bounded_vec_loop_then_overflow() -> Vec<u64> {
    let mut v: Vec<u64> = Vec::with_capacity(128);
    for i in 0..128u64 {
        // Proven allocation-free by interval + relational abstract interpretation!
        v.push(i);
    }
    // 129th push exceeds capacity (128/128) -> conditional allocation!
    v.push(128);
    v
}

fn string_clone_conditional(s: &String) -> String {
    s.clone()
}

fn cow_owned_is_free() {
    let mut owned: Cow<'static, str> = Cow::Owned(String::new());
    let _r = owned.to_mut();
}

fn cow_borrowed_allocates() {
    let mut borrowed: Cow<'static, str> = Cow::Borrowed("hello");
    let _r = borrowed.to_mut();
}

fn iterator_collect_dependent(slice: &[u64]) -> Vec<u64> {
    slice.iter().copied().collect()
}

/// `truncate(2)` keeps two bytes: the three of the second `push_str` exceed the capacity.
fn push_str_after_string_truncate() -> String {
    let mut s = String::with_capacity(4);
    s.push_str("abcd");
    s.truncate(2);
    s.push_str("xyz");
    s
}

fn main() {
    let _ = bounded_vec_loop_then_overflow();
    let s = String::new();
    let _ = string_clone_conditional(&s);
    cow_owned_is_free();
    cow_borrowed_allocates();
    let _ = iterator_collect_dependent(&[1, 2, 3]);
    let _ = push_str_after_string_truncate();
}
