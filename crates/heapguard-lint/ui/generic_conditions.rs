//! The conditions of generic functions: the calls through their type parameters, which each
//! instance resolves. They make no diagnostic; a marked generic function holds when it is
//! allocation-free under its conditions and each of its instances in the crate is allocation-free,
//! and a violation notes its conditions.

/// @heapguard:alloc_free
/// Allocation-free if `T::clone` is, and its `u32` instance is: it holds.
fn first_clone<T: Clone>(x: &T) -> T {
    x.clone()
}

/// @heapguard:alloc_free
/// Allocates itself: a violation that notes its conditions.
fn nested<T: Clone + Default>(x: &T) -> Vec<T> {
    let mut items = Vec::with_capacity(2);
    items.push(x.clone());
    items.push(T::default());
    items
}

/// @heapguard:alloc_free
/// Allocation-free if `T::clone` is, but its `String` instance allocates: a violation that names
/// the instance.
fn clone_pair<T: Clone>(x: &T) -> (T, T) {
    (x.clone(), x.clone())
}

/// @heapguard:alloc_free
/// Conditions on projections: `<I as IntoIterator>::into_iter` and the `count` of its iterator.
fn count_items<I: IntoIterator>(items: I) -> usize {
    items.into_iter().count()
}

/// @heapguard:alloc_free
/// The call of a closure is a condition: its allocating instance fails.
fn apply<F: Fn(u32) -> u32>(f: F) -> u32 {
    f(1)
}

/// @heapguard:alloc_free
/// A higher-ranked bound: `<&T as IntoIterator>::into_iter`.
fn sum_all<T>(items: &T) -> u32
where
    for<'a> &'a T: IntoIterator<Item = &'a u32>,
{
    items.into_iter().sum()
}

/// @heapguard:alloc_free
/// A specialized call (`Vec::extend_from_slice` of `T: Clone`) allocates by itself.
fn extend_all<T: Clone>(items: &mut Vec<T>, more: &[T]) {
    items.extend_from_slice(more);
}

struct Noisy;

impl Drop for Noisy {
    fn drop(&mut self) {
        let _ = vec![1u8; 4];
    }
}

/// @heapguard:alloc_free
/// The drop of `(T, U)` is two conditions; the destructor of `Noisy` allocates.
fn drop_pair<T, U>(pair: (T, U)) {
    let _ = pair;
}

/// @heapguard:alloc_free
/// The drop of a slice of `T` is the drop of each element: the condition is `drop(T)`, as for the
/// drop of a `Vec<T>`, and its `Noisy` instance fails.
fn drop_slice<T>(items: &mut [std::mem::ManuallyDrop<T>]) {
    let items = std::ptr::from_mut(items) as *mut [T];
    // SAFETY: `ManuallyDrop<T>` has the layout of `T`, and the caller never uses the dropped
    // elements again.
    unsafe { std::ptr::drop_in_place(items) };
}

/// @heapguard:alloc_free
/// A `dyn` call stays unknown, not a condition.
fn call_dyn<T>(x: T, f: &dyn Fn(T) -> u32) -> u32 {
    f(x)
}

/// @heapguard:alloc_free
/// A call through a function pointer stays unknown, not a condition.
fn call_pointer<T>(x: T, f: fn(T) -> u32) -> u32 {
    f(x)
}

#[derive(Clone)]
struct W<T>(T);

/// @heapguard:alloc_free
/// A polymorphic recursion stops at the recursion limit: unknown, not a condition.
fn nest<T: Clone>(x: &T, depth: u32) -> u32 {
    if depth == 0 {
        let _ = x.clone();
        0
    } else {
        nest(&W(x.clone()), depth - 1)
    }
}

fn dup_first<I: Iterator>(mut items: I) -> Option<(I::Item, I::Item)>
where
    I::Item: Clone,
{
    let x = items.next()?;
    Some((x.clone(), x))
}

/// Walks `dup_first::<J>` first, where `J::Item` is `u32`, whose clone does not allocate.
fn first_pair_u32<J: Iterator<Item = u32>>(items: J) -> Option<(u32, u32)> {
    dup_first(items)
}

/// @heapguard:alloc_free
/// Calls the same instance `dup_first::<J>` under other bounds: its conditions keep the clone of
/// `J::Item`, and its `String` instance fails.
fn first_pair<J: Iterator>(items: J) -> Option<(J::Item, J::Item)>
where
    J::Item: Clone,
{
    dup_first(items)
}

fn double(x: u32) -> u32 {
    x * 2
}

fn main() {
    let _ = first_clone(&1u32);
    let _ = nested(&1u8);
    let _ = clone_pair(&String::new());
    let _ = count_items([1u8, 2]);
    let _ = apply(|x| x + 1);
    let _ = apply(|x| u32::try_from(vec![x].len()).unwrap_or(0));
    let _ = sum_all(&[1u32, 2]);
    extend_all(&mut Vec::new(), &[1u8]);
    drop_pair((1u8, Noisy));
    drop_slice(&mut [std::mem::ManuallyDrop::new(Noisy)]);
    let _ = call_dyn(1u8, &|x| u32::from(x));
    let _ = call_pointer(2, double);
    let _ = nest(&1u8, 3);
    let _ = first_pair_u32([1u32].into_iter());
    let _ = first_pair(vec![String::new()].into_iter());
}
