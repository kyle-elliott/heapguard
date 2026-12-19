// rustc-env:DYLINT_TOML=heapguard_lint = { max_conditions = 2 }
//! With `max_conditions = 2`, a generic function with more conditions is unknown
//! (`condition limit reached`); so is a call whose condition has more type nodes than a condition
//! keeps (256).

/// @heapguard:alloc_free
/// Two conditions: allocation-free if they are, and its `u32` instance is.
fn two<T: Clone + Default>(x: &T) -> (T, T) {
    (x.clone(), T::default())
}

/// @heapguard:alloc_free
/// More conditions than a function keeps: unknown.
fn more<T: Clone + Default + PartialEq>(x: &T) -> bool {
    x.clone() == T::default()
}

trait Visit {
    fn visit(&self) -> usize;
}

type P2<T> = (T, T);
type P8<T> = P2<P2<P2<T>>>;
type P128<T> = P8<P8<P2<T>>>;
type P256<T> = P2<P128<T>>;

/// @heapguard:alloc_free
/// `<P128<T> as Visit>::visit` has 255 type nodes: a condition.
fn visit_128<T>(x: &P128<T>) -> usize
where
    P128<T>: Visit,
{
    x.visit()
}

/// @heapguard:alloc_free
/// `<P256<T> as Visit>::visit` has 511: unknown.
fn visit_256<T>(x: &P256<T>) -> usize
where
    P256<T>: Visit,
{
    x.visit()
}

fn main() {
    let _ = two(&1u32);
    let _ = more(&1u32);
}
