//! Counts the heap allocations and the time of the scanner over a fixed log.
//!
//! `cargo run --release --example alloc_count`

use lexer::scan::{count_keywords, report};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// The passes over the log, enough for a stable time.
const PASSES: usize = 20_000;

/// The system allocator, counting the allocations and reallocations.
struct Counting;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

// SAFETY: forwards every call to `System` unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller's contract of `GlobalAlloc::alloc`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract of `GlobalAlloc::dealloc`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller's contract of `GlobalAlloc::realloc`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

const LOG: &[&str] = &[
    "2026-12-01 INFO request served in 3ms",
    "2026-12-01 WARN slow disk on sda",
    "2026-12-01 ERROR timeout talking to db-2",
    "2026-12-01 INFO cache hit ratio 0.97",
    "2026-12-01 ERROR panic in worker 7: index out of bounds",
];

fn main() {
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    let start = Instant::now();
    let mut keywords = 0;
    for _ in 0..PASSES {
        for line in LOG {
            keywords += count_keywords(std::hint::black_box(line));
        }
    }
    let elapsed = start.elapsed();
    let count_allocations = ALLOCATIONS.load(Ordering::Relaxed) - before;

    let before = ALLOCATIONS.load(Ordering::Relaxed);
    let summary = report(LOG);
    let report_allocations = ALLOCATIONS.load(Ordering::Relaxed) - before;

    println!(
        "keywords={keywords} count_keywords: allocations={count_allocations} time={elapsed:?}"
    );
    println!(
        "report: allocations={report_allocations} bytes={}",
        summary.len()
    );
}
