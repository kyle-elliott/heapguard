//! `collect` into a `Vec` from in-place adapters over a `vec::IntoIter`: the standard library
//! writes the items into the buffer of the source when the layouts allow it.

use std::collections::VecDeque;

// 1. Proven allocation-free: the element keeps its size and alignment.
fn same_layout(items: Vec<u32>) -> Vec<i32> {
    items.into_iter().map(|x| x.cast_signed()).collect()
}

// 2. Proven allocation-free: a chain of in-place adapters, and `Vec::from_iter`.
fn adapters(items: Vec<u64>, n: usize) -> Vec<u64> {
    let kept = items
        .into_iter()
        .enumerate()
        .filter(|(i, _)| i % 2 == 0)
        .map(|(i, x)| x ^ i as u64)
        .take(n);
    Vec::from_iter(kept.skip(1))
}

// 3. Proven allocation-free: the source element is a whole number of destination elements, so
//    the buffer holds a whole number of them.
fn smaller_multiple(items: Vec<[u32; 4]>) -> Vec<u32> {
    items.into_iter().map(|[a, b, c, d]| a ^ b ^ c ^ d).collect()
}

// 4. A source capacity whose bytes are not a whole number of destination elements: the buffer
//    shrinks.
fn shrinks(items: Vec<[u32; 3]>) -> Vec<[u32; 2]> {
    items.into_iter().map(|[a, b, c]| [a, b ^ c]).collect()
}

// 5. Another alignment: a new buffer.
fn other_alignment(items: Vec<u64>) -> Vec<[u32; 2]> {
    items.into_iter().map(|x| [x as u32, (x >> 32) as u32]).collect()
}

// 6. A larger destination element: a new buffer.
fn larger(items: Vec<u32>) -> Vec<u64> {
    items.into_iter().map(u64::from).collect()
}

// 7. A source that is not a `Vec`: a new buffer.
fn from_deque(items: VecDeque<u32>) -> Vec<u32> {
    items.into_iter().map(|x| x + 1).collect()
}

fn main() {
    let _ = same_layout(Vec::new());
    let _ = adapters(Vec::new(), 4);
    let _ = smaller_multiple(Vec::new());
    let _ = shrinks(Vec::new());
    let _ = other_alignment(Vec::new());
    let _ = larger(Vec::new());
    let _ = from_deque(VecDeque::new());
}
