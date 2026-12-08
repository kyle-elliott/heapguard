//! Precision of the capacity and length tracking: literals, loops and reserved buffers.

fn string_literal_capacity_tracking() -> String {
    let mut s = String::with_capacity(16);
    // 5 bytes <= 16: proven allocation-free!
    s.push_str("hello");
    // 11 bytes <= 16: proven allocation-free!
    s.push_str(" world");
    // 20 bytes > 16: capacity exhausted!
    s.push_str("overflow!");
    s
}

fn add_one(x: u64) -> u64 {
    x + 1
}

fn make_box() -> Box<u64> {
    Box::new(7u64)
}

fn const_fn_ptr_resolution() {
    let free_fn: fn(u64) -> u64 = add_one;
    // Resolved statically to `add_one` -> allocation-free!
    let _ = free_fn(41);

    let alloc_fn: fn() -> Box<u64> = make_box;
    // Resolved statically to `make_box` -> transitive allocation (NOT Unknown)!
    let _ = alloc_fn();
}

trait Task {
    fn run(&self);
}

struct FreeTask;
impl Task for FreeTask {
    fn run(&self) {}
}

struct AllocTask;
impl Task for AllocTask {
    fn run(&self) {
        let _ = Box::new(1u64);
    }
}

fn local_dyn_devirtualization() {
    let f = FreeTask;
    let t1: &dyn Task = &f;
    // Devirtualized locally to `FreeTask::run` -> allocation-free!
    t1.run();

    let a = AllocTask;
    let t2: &dyn Task = &a;
    // Devirtualized locally to `AllocTask::run` -> transitive allocation!
    t2.run();
}

unsafe extern "C" {
    fn external_c_hook();
}

fn calls_ffi() {
    unsafe {
        external_c_hook();
    }
}

fn main() {
    let _ = string_literal_capacity_tracking();
    const_fn_ptr_resolution();
    local_dyn_devirtualization();
    calls_ffi();
}
