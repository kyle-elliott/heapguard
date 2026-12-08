//! Allocations in macro expansions and behind `dyn` calls.
#![expect(dead_code, reason = "the fixture keeps items that only the analysis reads")]
trait Worker {
    fn work(&self);
}

fn macro_format(n: u64) -> String {
    format!("value: {}", n)
}

fn macro_vec() -> Vec<u64> {
    vec![1u64, 2, 3]
}

fn dynamic_dispatch_unknown(w: &dyn Worker) {
    w.work();
}

fn fn_ptr_unknown(f: fn()) {
    f();
}

#[warn(heap_deallocation)]
fn explicit_drop_deallocation(b: Box<u64>) {
    let _moved = b;
}

fn main() {
    let _ = macro_format(42);
    let _ = macro_vec();
    let b = Box::new(1u64);
    explicit_drop_deallocation(b);
}
