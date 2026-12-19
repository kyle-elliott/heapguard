//! A function of the standard library that takes callbacks is never a pure leaf by its path: its
//! body decides. `RawWakerVTable::new` only stores the functions that it takes, so building a
//! table of allocating functions stays allocation-free; only the functions allocate.

use std::task::{RawWaker, RawWakerVTable};

static NOOP: RawWakerVTable = RawWakerVTable::new(noop_clone, noop, noop, noop);

fn noop_clone(data: *const ()) -> RawWaker {
    RawWaker::new(data, &NOOP)
}

fn noop(_: *const ()) {}

// Allocates: a box per clone.
fn boxed_clone(data: *const ()) -> RawWaker {
    RawWaker::new(Box::into_raw(Box::new(data)).cast(), &NOOP)
}

// Allocates: a vector per wake.
fn boxed_wake(data: *const ()) {
    drop(vec![data]);
}

// Proven allocation-free: the table holds the functions without calling them.
fn boxed_vtable() -> RawWakerVTable {
    RawWakerVTable::new(boxed_clone, boxed_wake, boxed_wake, noop)
}

fn main() {
    let vtable = boxed_vtable();
    let _ = (vtable, noop_clone(std::ptr::null()));
}
