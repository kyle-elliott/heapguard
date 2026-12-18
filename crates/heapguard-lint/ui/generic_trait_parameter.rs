//! kyle-elliott/heapguard#3: a trait-method call through a type parameter in a polymorphic body is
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

/// Passes `f` on in a closure (kyle-elliott/heapguard#14): each instance calls the instance of
/// `Option::map` with its own closure, which the compiler prints alike for every `F`.
pub fn apply<F: Fn(u32) -> u32>(o: Option<u32>, f: F) -> Option<u32> {
    o.map(|x| f(x))
}

/// Resolves to a closure that does not allocate.
pub fn apply_free(o: Option<u32>) -> Option<u32> {
    apply(o, |x| x + 1)
}

/// Resolves to a closure that allocates.
pub fn apply_alloc(o: Option<u32>) -> Option<u32> {
    apply(o, |x| *Box::new(x))
}

/// Adds `$e` in a closure: the closure of each expansion prints with its span in the macro.
macro_rules! add_in_closure {
    ($o:expr, $e:expr) => {
        $o.map(|x| x + $e)
    };
}

/// Expands a closure that does not allocate.
pub fn add_free(o: Option<u32>) -> Option<u32> {
    add_in_closure!(o, 1)
}

/// Expands a closure that allocates, which prints like the closure of `add_free`.
pub fn add_alloc(o: Option<u32>) -> Option<u32> {
    add_in_closure!(o, *Box::new(1))
}

/// Collects into `Vec<()>`, which never allocates: the model of `collect` reads the target
/// type of a call through a type parameter too, and the `next` of the iterator stays unknown.
pub fn collect_units<I: Iterator<Item = ()>>(iter: I) -> Vec<()> {
    iter.collect()
}

/// Collects into `Vec<u8>`, which may allocate: the witness names the call through the type
/// parameter with its arguments, as it names any other callee.
pub fn collect_bytes<I: Iterator<Item = u8>>(iter: I) -> Vec<u8> {
    iter.collect()
}

/// Collects into `()`, which the model leaves to the `FromIterator` of the target: the call
/// through the type parameter is unknown.
pub fn drain_units<I: Iterator<Item = ()>>(iter: I) {
    iter.collect::<()>()
}
