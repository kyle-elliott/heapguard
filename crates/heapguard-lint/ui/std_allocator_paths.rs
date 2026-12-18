//! kyle-elliott/heapguard#35: the allocator entry points that a `std` crate prints under the `std`
//! facade end the walk: `std::alloc::alloc` and the `Allocator` methods of `Global`.
#![crate_type = "lib"]

use std::alloc::Layout;
use std::sync::Arc;

/// `std::alloc::alloc` is the allocation itself.
///
/// # Safety
///
/// `layout` has a non-zero size.
pub unsafe fn raw(layout: Layout) -> *mut u8 {
    unsafe { std::alloc::alloc(layout) }
}

/// `Arc<[T]>::from(Vec<T>)` allocates the shared slice through `<Global as Allocator>::allocate`.
pub fn arc_slice(v: Vec<u32>) -> Arc<[u32]> {
    v.into()
}
