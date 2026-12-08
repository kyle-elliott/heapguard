//! Function pointers with a known provenance and 1-CFA specializations of their callers.

use std::cell::Cell;

thread_local! {
    static TLS_VAL: Cell<u64> = const { Cell::new(7) };
}

fn tls_read_free() -> u64 {
    // Proven allocation-free: `LocalKey::with` resolves `TLS_VAL`'s const `__getit` fn ptr!
    TLS_VAL.with(Cell::get)
}

fn tls_read_alloc() -> Box<u64> {
    // Catches transitive allocation inside callback while resolving `TLS_VAL`'s `__getit`!
    TLS_VAL.with(|c| Box::new(c.get()))
}

struct PureDesc {
    check: fn(u64) -> bool,
}

fn is_even(x: u64) -> bool {
    x % 2 == 0
}
fn is_nonzero(x: u64) -> bool {
    x != 0
}

const PURE_TABLE: [PureDesc; 2] = [
    PureDesc { check: is_even },
    PureDesc { check: is_nonzero },
];

fn const_table_free(x: u64) -> bool {
    // Proven allocation-free: `PURE_TABLE` const provenances resolve all `check` targets!
    for d in &PURE_TABLE {
        if !(d.check)(x) {
            return false;
        }
    }
    true
}

struct AllocDesc {
    make: fn(u64) -> Option<Box<u64>>,
}

fn make_none(_x: u64) -> Option<Box<u64>> {
    None
}
fn make_box(x: u64) -> Option<Box<u64>> {
    Some(Box::new(x))
}

const ALLOC_TABLE: [AllocDesc; 2] = [
    AllocDesc { make: make_none },
    AllocDesc { make: make_box },
];

fn const_table_alloc(x: u64) -> Option<Box<u64>> {
    // Catches transitive allocation from `make_box` inside `ALLOC_TABLE`!
    for d in &ALLOC_TABLE {
        if let Some(b) = (d.make)(x) {
            return Some(b);
        }
    }
    None
}

fn apply_dyn_cb(x: u64, f: &mut dyn FnMut(u64)) {
    f(x);
}

fn caller_dyn_cb_free() {
    let mut acc = 0u64;
    // 1-CFA devirtualizes `f` to the concrete closure -> proven allocation-free!
    apply_dyn_cb(5, &mut |v| {
        acc += v;
    });
}

fn caller_dyn_cb_alloc() {
    let mut last: Option<Box<u64>> = None;
    // 1-CFA devirtualizes `f` -> catches transitive `Box::new` allocation!
    apply_dyn_cb(5, &mut |v| {
        last = Some(Box::new(v));
    });
}

fn apply_fn_arg(x: u64, f: fn(u64) -> u64) -> u64 {
    f(x)
}

fn pure_inc(x: u64) -> u64 {
    x.wrapping_add(1)
}

fn alloc_inc(x: u64) -> u64 {
    let b = Box::new(x);
    *b + 1
}

fn caller_fn_arg_free() -> u64 {
    // 1-CFA specializes `apply_fn_arg` with `pure_inc` -> proven allocation-free!
    apply_fn_arg(10, pure_inc)
}

fn caller_fn_arg_alloc() -> u64 {
    // 1-CFA specializes `apply_fn_arg` with `alloc_inc` -> catches transitive allocation!
    apply_fn_arg(10, alloc_inc)
}

fn main() {
    let _ = tls_read_free();
    let _ = tls_read_alloc();
    let _ = const_table_free(4);
    let _ = const_table_alloc(4);
    caller_dyn_cb_free();
    caller_dyn_cb_alloc();
    let _ = caller_fn_arg_free();
    let _ = caller_fn_arg_alloc();
}
