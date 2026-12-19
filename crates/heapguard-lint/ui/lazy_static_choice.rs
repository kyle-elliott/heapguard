//! kyle-elliott/heapguard#101: a reference that may point to one of several `static LazyLock`s
//! runs the initializer of each of them: `pick` and `pick_b` choose `&A` or `&B` in either order,
//! and both allocate in `make_a`. A reference that may also point to another `LazyLock` runs an
//! initializer that the analysis does not see.

use std::sync::LazyLock;

fn make_a() -> Vec<u8> {
    vec![1, 2, 3]
}

static A: LazyLock<Vec<u8>> = LazyLock::new(make_a);
static B: LazyLock<Vec<u8>> = LazyLock::new(Vec::new);

fn pick(c: bool) -> usize {
    let s: &LazyLock<Vec<u8>> = if c { &A } else { &B };
    s.len()
}

fn pick_b(c: bool) -> usize {
    let s: &LazyLock<Vec<u8>> = if c { &B } else { &A };
    s.len()
}

fn pick_other(c: bool, other: &LazyLock<Vec<u8>>) -> usize {
    let s: &LazyLock<Vec<u8>> = if c { &B } else { other };
    s.len()
}

fn main() {
    let _ = pick(true);
    let _ = pick_b(true);
    let _ = pick_other(true, &A);
}
