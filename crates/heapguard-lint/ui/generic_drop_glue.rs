//! kyle-elliott/heapguard#42: the drop glue of a type of the type parameters in a polymorphic
//! body. A type that the typing environment proves `Copy` has none, so its drop does nothing; any
//! other is a call through the type parameter, which each instance resolves.
#![crate_type = "lib"]

use std::mem::MaybeUninit;
use std::ptr;

/// Drops a slice of a `Copy` type, which has no drop glue: no effect.
pub fn drop_copy_slice<T: Copy>(s: &mut [T]) {
    unsafe { ptr::drop_in_place(s as *mut [T]) }
}

/// A buffer whose `Drop` drops the initialized elements as a slice, as the `Drop` of `SmallVec`.
pub struct InlineBuf<T, const N: usize> {
    len: usize,
    data: [MaybeUninit<T>; N],
}

impl<T, const N: usize> Drop for InlineBuf<T, N> {
    fn drop(&mut self) {
        let slice = ptr::slice_from_raw_parts_mut(self.data.as_mut_ptr().cast::<T>(), self.len);
        unsafe { ptr::drop_in_place(slice) }
    }
}

/// Drops a buffer of a `Copy` type: its `Drop` drops a slice without drop glue.
pub fn inline_buf_len<T: Copy>(x: T) -> usize {
    let mut buf = InlineBuf::<T, 4> {
        len: 0,
        data: [const { MaybeUninit::uninit() }; 4],
    };
    buf.data[0].write(x);
    buf.len = 1;
    buf.len
}

/// Drops a slice of any type: the drop glue of `[T]` is unknown through the type parameter.
pub fn drop_slice<T>(s: &mut [T]) {
    unsafe { ptr::drop_in_place(s as *mut [T]) }
}

/// Drops a slice of a `Copy` type through `drop_slice`: the facts of this caller hold in the call.
pub fn drop_copy_slice_through<T: Copy>(s: &mut [T]) {
    drop_slice(s);
}

/// Resolves the drop glue of `[String]`, which frees each string.
#[warn(heap_deallocation)]
pub fn drop_strings(s: &mut [String]) {
    drop_slice(s);
}
