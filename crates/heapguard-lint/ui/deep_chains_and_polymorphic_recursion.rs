//! kyle-elliott/heapguard#87: the walk follows a finite chain of distinct generic instances to its
//! end, however deep, and bounds only a polymorphic recursion, whose instances grow without end.
#![crate_type = "lib"]

pub trait Walk {
    fn walk(&self) -> usize;
}

/// One level of nesting: its walk calls the walk of the level below, an instance of the same
/// function with smaller type arguments.
pub struct N<T>(pub T);

impl<T: Walk> Walk for N<T> {
    fn walk(&self) -> usize {
        self.0.walk()
    }
}

/// The bottom of the chain allocates.
impl Walk for u8 {
    fn walk(&self) -> usize {
        vec![*self; 4].len()
    }
}

type N4<T> = N<N<N<N<T>>>>;
type N16<T> = N4<N4<N4<N4<T>>>>;
/// 40 levels of nesting above the `u8`.
pub type Deep = N16<N16<N4<N4<u8>>>>;

/// The walk of `Deep` calls 40 instances of `<N<T> as Walk>::walk` down to the allocation of
/// `<u8 as Walk>::walk`, deeper than any fixed bound of the call depth: the call allocates.
pub fn deep(value: &Deep) -> usize {
    value.walk()
}

/// A polymorphic recursion: each instance calls one with a larger type argument, without end.
#[expect(
    heap_unknown_effect,
    reason = "the walk of the generic body stops at the recursion limit as that of `grow_root`"
)]
fn grow<T>(value: T, depth: usize) -> usize {
    if depth == 0 {
        return size_of_val(&value);
    }
    grow((value,), depth - 1)
}

/// The walk enters `grow::<u8>`, `grow::<(u8,)>` and so on up to the recursion limit, and leaves
/// the call past it unknown.
pub fn grow_root(depth: usize) -> usize {
    grow(1u8, depth)
}
