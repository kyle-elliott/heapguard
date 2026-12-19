//! Generic functions that a call reaches through a function pointer without their type arguments
//! (the hand-rolled vtable of `bytes`): their conditions are over their own type parameters, which
//! the call does not give, so they are unknowns of the call (`generic target of an indirect
//! call`), from a monomorphic caller and from a polymorphic one whose type parameter has the same
//! name and index alike. A caller that holds the table (`main`) resolves the instance that it
//! holds.

use std::marker::PhantomData;

pub struct Shared {
    data: *mut (),
    drop: unsafe fn(*mut ()),
}

unsafe fn owned_drop<T>(data: *mut ()) {
    drop(unsafe { Box::from_raw(data.cast::<T>()) });
}

fn share<T>(value: T) -> Shared {
    Shared {
        data: Box::into_raw(Box::new(value)).cast(),
        drop: owned_drop::<T>,
    }
}

/// @heapguard:alloc_free
fn release(shared: &Shared) {
    unsafe { (shared.drop)(shared.data) }
}

/// @heapguard:alloc_free
/// `T` is not the `T` of `owned_drop`: `drop(T)` is no condition of this function.
fn release_generic<T>(shared: &Shared, _marker: PhantomData<T>) {
    unsafe { (shared.drop)(shared.data) }
}

fn main() {
    let shared = share(String::new());
    release_generic::<u8>(&shared, PhantomData);
    release(&shared);
}
