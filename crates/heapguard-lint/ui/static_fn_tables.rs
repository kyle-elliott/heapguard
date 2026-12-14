//! Calls through function pointers loaded from `static` tables: the functions of an immutable
//! initializer, and unknown for memory that the program can write.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

// 1. Proven allocation-free: `READERS` holds `read_a` and `read_b` only.
static READERS: [fn(&[u8]) -> u64; 2] = [read_a, read_b];

fn read_a(b: &[u8]) -> u64 {
    u64::from(b[0])
}

fn read_b(b: &[u8]) -> u64 {
    b.len() as u64
}

fn head(bytes: &[u8], i: usize) -> u64 {
    READERS[i](bytes)
}

// 2. One entry of the table allocates: the witness goes through it.
static STEPS: [fn(u64) -> u64; 2] = [step_pure, step_boxed];

fn step_pure(x: u64) -> u64 {
    x + 1
}

fn step_boxed(x: u64) -> u64 {
    *Box::new(x)
}

fn step(x: u64, i: usize) -> u64 {
    STEPS[i](x)
}

// 3. A `static mut` table can hold any function: unknown.
static mut PATCHED: [fn(u64) -> u64; 1] = [step_pure];

fn patched(x: u64) -> u64 {
    // SAFETY: the fixture runs on one thread.
    unsafe { PATCHED[0](x) }
}

// 4. Interior mutability makes the memory of a `static` writable: unknown.
struct Counted {
    run: fn(u64) -> u64,
    calls: AtomicUsize,
}

static COUNTED: Counted = Counted {
    run: step_pure,
    calls: AtomicUsize::new(0),
};

fn counted(x: u64) -> u64 {
    COUNTED.calls.fetch_add(1, Ordering::Relaxed);
    (COUNTED.run)(x)
}

// 5. Proven allocation-free: a plan of nested slices, structs and `Option<fn>` that a function
//    returns, that a generic walker reads through a reference, a struct of its own and a closure.
struct Plan {
    cond: fn(u64) -> bool,
    runs: &'static [Option<fn(u64) -> u64>],
}

static SHORT: Plan = Plan {
    cond: is_small,
    runs: &[Some(step_pure), None],
};

static LONG: Plan = Plan {
    cond: is_even,
    runs: &[Some(double)],
};

fn is_small(x: u64) -> bool {
    x < 8
}

fn is_even(x: u64) -> bool {
    x % 2 == 0
}

fn double(x: u64) -> u64 {
    x.wrapping_mul(2)
}

fn plan(long: bool) -> &'static Plan {
    if long { &LONG } else { &SHORT }
}

struct Walk<'a> {
    plan: &'a Plan,
    at: usize,
}

fn walk(plan: &Plan, x: u64) -> u64 {
    let walk = Walk { plan, at: 0 };
    let held = |value: &u64| (walk.plan.cond)(*value);
    if [x].iter().all(held) {
        if let Some(run) = walk.plan.runs[walk.at] {
            return run(x);
        }
    }
    x
}

fn decode(x: u64, long: bool) -> u64 {
    walk(plan(long), x)
}

// 6. A table in a local that a mutable borrow may rewrite: unknown.
fn rewrite(table: &mut [fn(u64) -> u64; 1]) {
    table[0] = step_boxed;
}

fn rewritten(x: u64) -> u64 {
    let mut table: [fn(u64) -> u64; 1] = [step_pure];
    rewrite(&mut table);
    table[0](x)
}

// 7. A method of `AtomicPtr` that the index does not know may write any function: unknown.
static SLOT_UPDATED: AtomicPtr<()> = AtomicPtr::new(step_pure as *mut ());

fn install_updated() {
    let _ = SLOT_UPDATED.try_update(Ordering::SeqCst, Ordering::SeqCst, |_| {
        Some(step_boxed as *mut ())
    });
}

fn dispatch_updated(x: u64) -> u64 {
    // SAFETY: the slot holds a `fn(u64) -> u64`.
    let f: fn(u64) -> u64 = unsafe { std::mem::transmute(SLOT_UPDATED.load(Ordering::Relaxed)) };
    f(x)
}

// 8. A function that takes a reference to a `static` cell may write any function into it:
//    unknown.
static CELL: OnceLock<fn(u64) -> u64> = OnceLock::new();

fn install_cell(cell: &OnceLock<fn(u64) -> u64>) {
    let _ = cell.set(step_boxed);
}

fn dispatch_cell(x: u64) -> u64 {
    install_cell(&CELL);
    let f = CELL.get_or_init(|| step_pure);
    f(x)
}

// 9. A write through a reference that another `static` holds may write any function: unknown.
static SLOT_HELD: AtomicPtr<()> = AtomicPtr::new(step_pure as *mut ());
static HOLDER: (AtomicUsize, [&AtomicPtr<()>; 2]) =
    (AtomicUsize::new(0), [&SLOT_HELD, &SLOT_HELD]);

fn install_held(i: usize) {
    HOLDER.1[i].store(step_boxed as *mut (), Ordering::SeqCst);
}

fn dispatch_held(x: u64) -> u64 {
    // SAFETY: the slot holds a `fn(u64) -> u64`.
    let f: fn(u64) -> u64 = unsafe { std::mem::transmute(SLOT_HELD.load(Ordering::Relaxed)) };
    f(x)
}

// 10. A method of the crate named like a slice accessor (`get`) may return another function than
//     those of its receiver: the witness goes through the one it returns.
struct Table {
    runs: [fn(u64) -> u64; 1],
}

impl Table {
    fn get(&self, x: u64, other: fn(u64) -> u64) -> fn(u64) -> u64 {
        if x == 0 { other } else { self.runs[0] }
    }
}

fn table_get(x: u64) -> u64 {
    let table = Table { runs: [step_pure] };
    let f = table.get(x, step_boxed);
    f(x)
}

fn main() {
    let _ = head(&[1, 2], 1);
    let _ = step(1, 1);
    let _ = patched(1);
    let _ = counted(1);
    let _ = decode(3, true);
    let _ = rewritten(1);
    install_updated();
    let _ = dispatch_updated(1);
    let _ = dispatch_cell(1);
    install_held(1);
    let _ = dispatch_held(1);
    let _ = table_get(0);
}
