//! napbat/heapguard#3: a trait-method call through a type parameter in a polymorphic body is
//! unknown (any implementation may allocate); a monomorphized instance resolves it to the impl.
#![crate_type = "lib"]

pub trait Source {
    fn size(&self) -> usize;
}

/// Any implementation may allocate, so this is not provably allocation-free.
pub fn generic_size<S: Source>(source: &S) -> usize {
    source.size()
}

pub struct Heap;

impl Source for Heap {
    fn size(&self) -> usize {
        vec![1u8, 2, 3].len()
    }
}

pub struct Stack;

impl Source for Stack {
    fn size(&self) -> usize {
        3
    }
}

/// Resolves to `<Heap as Source>::size`, which allocates.
pub fn heap_size() -> usize {
    generic_size(&Heap)
}

/// Resolves to `<Stack as Source>::size`, which does not.
pub fn stack_size() -> usize {
    generic_size(&Stack)
}
