//! Allocations inside closures and the combinators that call them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicPtr, Ordering};

// 1. Crate-local `static AtomicPtr<()>` SIMD-style dispatch:
//    Closed pure set {simd_detect, simd_fast, simd_scalar} -> PROVEN ALLOCATION-FREE!
static PURE_SIMD_FN: AtomicPtr<()> = AtomicPtr::new(simd_detect as *mut ());

fn simd_scalar(x: u64) -> u64 {
    x.wrapping_add(1)
}

fn simd_fast(x: u64) -> u64 {
    x.wrapping_mul(3)
}

fn simd_detect(x: u64) -> u64 {
    let chosen: fn(u64) -> u64 = if x & 1 == 0 { simd_fast } else { simd_scalar };
    PURE_SIMD_FN.store(chosen as *mut (), Ordering::Relaxed);
    chosen(x)
}

fn call_pure_simd(x: u64) -> u64 {
    let raw = PURE_SIMD_FN.load(Ordering::Relaxed);
    let f: fn(u64) -> u64 = unsafe { core::mem::transmute(raw) };
    f(x)
}

// 2. Crate-local `static AtomicPtr<()>` with one allocating implementation -> catches Transitive!
static MIXED_SIMD_FN: AtomicPtr<()> = AtomicPtr::new(mixed_pure as *mut ());

fn mixed_pure(x: u64) -> u64 {
    x + 1
}

fn mixed_alloc(x: u64) -> u64 {
    let b = Box::new(x);
    *b
}

fn install_mixed_alloc() {
    MIXED_SIMD_FN.store(mixed_alloc as *mut (), Ordering::Relaxed);
}

fn call_mixed_simd(x: u64) -> u64 {
    let raw = MIXED_SIMD_FN.load(Ordering::Relaxed);
    let f: fn(u64) -> u64 = unsafe { core::mem::transmute(raw) };
    f(x)
}

// 3. Private struct field holding `fn(u64) -> u64`:
//    Closed pure set -> PROVEN ALLOCATION-FREE!
struct PureVTable {
    step: fn(u64) -> u64,
}

impl PureVTable {
    fn fast() -> Self {
        Self { step: simd_fast }
    }

    fn scalar() -> Self {
        Self { step: simd_scalar }
    }

    fn invoke(&self, x: u64) -> u64 {
        (self.step)(x)
    }
}

// 4. Private struct field poisoned by an arbitrary `fn` parameter -> stays SOUNDLY UNKNOWN!
struct PoisonedVTable {
    cb: fn(u64) -> u64,
}

impl PoisonedVTable {
    fn from_user(cb: fn(u64) -> u64) -> Self {
        Self { cb }
    }

    fn invoke(&self, x: u64) -> u64 {
        (self.cb)(x)
    }
}

// 5. `HashMap::with_capacity(16)` + bounded loop of 8 inserts -> `map.insert` proven FREE!
fn preallocated_hashmap() -> HashMap<u64, u64> {
    let mut map = HashMap::with_capacity(16);
    for i in 0..8u64 {
        map.insert(i, i * 2);
    }
    map
}

fn main() {
    let _ = call_pure_simd(10);
    install_mixed_alloc();
    let _ = call_mixed_simd(20);

    let vt1 = PureVTable::fast();
    let vt2 = PureVTable::scalar();
    let _ = vt1.invoke(1);
    let _ = vt2.invoke(2);

    let pv = PoisonedVTable::from_user(std::hint::black_box(simd_fast));
    let _ = pv.invoke(3);

    let _ = preallocated_hashmap();
}
