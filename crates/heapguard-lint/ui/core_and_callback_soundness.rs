//! Soundness of generic `core` calls (`Into`, `Default`, `mem::take`, `Iterator::count`,
//! `FromResidual`, `fmt::Write`) and stdlib callbacks/clones (`in_place_collect`, ZST `Vec<()>`
//! ops, preallocated `resize`/`resize_with`/`extend_from_slice`, `Arc::make_mut`, `catch_unwind`).
#![crate_type = "lib"]

use core::fmt::Write as _;

/// `<&str as Into<String>>::into` lives in `core` and delegates to `String::from`.
pub fn str_into_string(s: &str) -> String {
    s.into()
}

/// `Option::unwrap_or_default` on `Box<u64>` invokes `Box::default` -> `Box::new`.
pub fn unwrap_box_default(x: Option<Box<u64>>) -> Box<u64> {
    x.unwrap_or_default()
}

/// `Option::unwrap_or_default` on a primitive stays allocation-free.
pub fn unwrap_u64_default(x: Option<u64>) -> u64 {
    x.unwrap_or_default()
}

/// `core::mem::take` on `Box<u64>` allocates a default `Box<u64>`.
pub fn take_box(x: &mut Box<u64>) -> Box<u64> {
    core::mem::take(x)
}

/// `Iterator::count` drives `Map::next`, which runs an allocating closure.
pub fn count_allocating_map(xs: &[u64]) -> usize {
    xs.iter().map(|&x| Box::new(x)).count()
}

/// `?` calls `FromResidual::from_residual` in `core`, which runs `<Box<u8> as From<u8>>::from`.
pub fn question_mark_alloc_err(r: Result<u8, u8>) -> Result<u8, Box<u8>> {
    Ok(r?)
}

/// Polymorphic `core::default::Default::default` on a type parameter is unknown.
pub fn generic_default<T: Default>() -> T {
    T::default()
}

/// `in_place_collect` reuses the `Vec` buffer (`BufferReuse::Whole`), but the `.map` step still
/// allocates a `Box` per element.
pub fn in_place_collect_alloc_map(items: Vec<usize>) -> Vec<Box<usize>> {
    items.into_iter().map(Box::new).collect()
}

/// `in_place_collect` with a generic `F: FnMut` cannot assume `f` is allocation-free.
pub fn in_place_collect_generic_map<F: FnMut(u32) -> i32>(items: Vec<u32>, f: F) -> Vec<i32> {
    items.into_iter().map(f).collect()
}

/// `Vec<()>` never allocates its buffer, but `collect` still runs the allocating `.map` closure.
pub fn zst_collect_alloc_map(items: Vec<u32>) -> Vec<()> {
    items
        .into_iter()
        .map(|x| {
            let _ = Box::new(x);
        })
        .collect()
}

/// `Vec<()>::resize_with` never allocates its buffer, but still runs the allocating closure.
pub fn zst_resize_with_alloc(v: &mut Vec<()>, n: usize) {
    v.resize_with(n, || {
        let _ = Box::new(1u64);
    });
}

/// `v.resize(4, s)` fits within capacity 8, but still clones `String` elements.
pub fn preallocated_resize_clones_string(s: String) -> Vec<String> {
    let mut v = Vec::with_capacity(8);
    v.resize(4, s);
    v
}

/// `v.resize_with(4, ...)` fits within capacity 8, but the closure allocates `Box<u64>`.
pub fn preallocated_resize_with_alloc_closure() -> Vec<Box<u64>> {
    let mut v = Vec::with_capacity(8);
    v.resize_with(4, || Box::new(1u64));
    v
}

/// `v.extend_from_slice(xs)` fits within capacity 8, but clones `String` elements.
pub fn preallocated_extend_from_slice_clones_string(xs: &[String; 2]) -> Vec<String> {
    let mut v = Vec::with_capacity(8);
    v.extend_from_slice(xs);
    v
}

/// `write!(&mut s, ...)` writes into a growable `String`.
pub fn write_into_string(s: &mut String, x: u32) {
    let _ = write!(s, "{x}");
}

/// `Arc::make_mut` of a shared `Arc` clones the payload: the clone of the `Vec<String>` joins
/// the call.
pub fn make_mut_clones_shared_payload(a: &mut std::sync::Arc<Vec<String>>) -> usize {
    std::sync::Arc::make_mut(a).len()
}

/// `catch_unwind` calls its closure through the function pointer that it passes to the
/// `catch_unwind` intrinsic: the `Box` of the closure is an allocation of the caller.
pub fn catch_unwind_boxes(x: u64) -> std::thread::Result<Box<u64>> {
    std::panic::catch_unwind(|| Box::new(x))
}
