//! Branch joins of the control-flow graph, closures and async bodies.

fn cfg_branch_join_proves_capacity(cond: bool) -> Vec<u64> {
    let mut v: Vec<u64> = Vec::with_capacity(2);
    if cond {
        v.push(1);
    } else {
        v.push(2);
    }
    // After branch join, len is [1, 1] < capacity [2, 2]: proven allocation-free!
    v.push(3);
    // Now len is [2, 2] == capacity [2, 2]: capacity exhausted!
    v.push(4);
    v
}

fn arith_capacity_and_extend_slice() -> Vec<u64> {
    let cap = 4usize * 2usize;
    let mut v: Vec<u64> = Vec::with_capacity(cap);
    // 4 <= 8: proven allocation-free!
    v.extend_from_slice(&[1, 2, 3, 4]);
    // 9 > 8: capacity exhausted!
    v.extend_from_slice(&[5, 6, 7, 8, 9]);
    v
}

fn symbolic_param_capacity(count: usize) -> Vec<u64> {
    Vec::with_capacity(count)
}

fn option_map_free(x: Option<u64>) -> Option<u64> {
    x.map(|v| v + 1)
}

fn option_map_allocates(x: Option<u64>) -> Option<Box<u64>> {
    x.map(|v| Box::new(v))
}

fn fndef_combinator_free(s: Option<&[u8]>) -> bool {
    s.is_some_and(<[u8]>::is_empty)
}

fn fndef_combinator_allocates(x: Option<u64>) -> Option<Box<u64>> {
    x.map(Box::new)
}

async fn async_alloc() -> Box<u64> {
    Box::new(42u64)
}

fn main() {
    let _ = cfg_branch_join_proves_capacity(true);
    let _ = arith_capacity_and_extend_slice();
    let _ = symbolic_param_capacity(10);
    let _ = option_map_free(Some(1));
    let _ = option_map_allocates(Some(1));
    let _ = fndef_combinator_free(Some(&[1, 2]));
    let _ = fndef_combinator_allocates(Some(1));
    let _fut = async_alloc();
    let _ = marked_generic_free_instance(&1u64);
    let _ = marked_generic_allocating_instance(&String::new());
}

/// @heapguard:alloc_free
/// kyle-elliott/heapguard#17: the marker of an `async fn` checks its body.
async fn marked_async_alloc(n: usize) -> usize {
    vec![0u8; n].len()
}

/// @heapguard:alloc_free
/// A generic body whose only unknown is a call through its type parameter holds through its
/// instances in the crate, as `--assert-alloc-free` checks it: `u64` clones without allocating.
fn marked_generic_free_instance<T: Clone>(x: &T) -> T {
    x.clone()
}

/// @heapguard:alloc_free
/// Its `String` instance allocates, so the marker fails.
fn marked_generic_allocating_instance<T: Clone>(x: &T) -> T {
    x.clone()
}
