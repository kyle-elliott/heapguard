//! The instances of a generic function over the closures of two generic methods are two
//! functions, although their names print alike: in a generic body, a closure prints by its span,
//! which the closures of every caller of `with_inner` share. Each keeps its own effects: `grow`
//! reserves through its closure, `count` only reads.
#![crate_type = "lib"]

use std::cell::UnsafeCell;

/// A value that one closure at a time changes.
pub struct Slot<T>(UnsafeCell<T>);

impl<T> Slot<T> {
    /// Runs `f` on the value.
    pub fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        // SAFETY: `Slot` is not `Sync`, and `f` gets the only reference.
        f(unsafe { &mut *self.0.get() })
    }
}

/// A list of tasks.
pub struct Tasks<S> {
    inner: Slot<Vec<S>>,
}

impl<S> Tasks<S> {
    /// Runs `f` on the list, through one closure for every `f`.
    fn with_inner<F: FnOnce(&mut Vec<S>) -> R, R>(&self, f: F) -> R {
        self.inner.with(|tasks| f(tasks))
    }

    /// @heapguard:alloc_free
    pub fn count(&self) -> usize {
        self.with_inner(|tasks| tasks.len())
    }

    /// @heapguard:alloc_free
    pub fn grow(&self) -> usize {
        self.with_inner(|tasks| {
            tasks.reserve(1);
            tasks.len()
        })
    }
}
