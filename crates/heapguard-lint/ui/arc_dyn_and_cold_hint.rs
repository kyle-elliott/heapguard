//! Precision of `Arc<dyn Trait>` / `Rc<dyn Trait>` devirtualization (local, 1-CFA, closed
//! private fields, `Arc::clone`) and `core::hint::cold_path()` branch coldness.
#![crate_type = "lib"]

use std::rc::Rc;
use std::sync::Arc;

/// Open public trait so CHA cannot close it; only local / 1-CFA / field flow can devirtualize.
pub trait Worker {
    fn run(&self) -> u64;
}

struct PureWorker;
impl Worker for PureWorker {
    fn run(&self) -> u64 {
        42
    }
}

struct AllocWorker;
impl Worker for AllocWorker {
    fn run(&self) -> u64 {
        *Box::new(1u64)
    }
}

/// A forwarding impl whose override allocates before it forwards.
impl<T: Worker + ?Sized> Worker for &T {
    fn run(&self) -> u64 {
        *Box::new(2u64) + (**self).run()
    }
}

/// Local `Arc<dyn Worker>` + `Arc::clone` devirtualizes to `PureWorker::run` (no `Unknown`).
pub fn local_arc_dyn_pure() -> u64 {
    let w: Arc<dyn Worker> = Arc::new(PureWorker);
    let w2 = Arc::clone(&w);
    w2.run()
}

/// Local `Rc<dyn Worker>` devirtualizes to `AllocWorker::run` (`Transitive`, not `Unknown`).
pub fn local_rc_dyn_alloc() -> u64 {
    let w: Rc<dyn Worker> = Rc::new(AllocWorker);
    w.run()
}

/// A `&dyn Worker` made of a `&PureWorker` runs the impl of the reference, `<&PureWorker as
/// Worker>::run`, which allocates: devirtualization must not peel the reference off `Self`.
pub fn local_ref_of_ref_dyn() -> u64 {
    let p = PureWorker;
    let w = &p;
    let d: &dyn Worker = &w;
    d.run()
}

fn run_arc_worker(w: &Arc<dyn Worker>) -> u64 {
    w.run()
}

/// 1-CFA specialization across `&Arc<dyn Worker>` resolves `PureWorker::run` as allocation-free.
pub fn cfa_arc_pure() -> u64 {
    let w: Arc<dyn Worker> = Arc::new(PureWorker);
    run_arc_worker(&w)
}

/// 1-CFA specialization across `&Arc<dyn Worker>` resolves `AllocWorker::run` as transitive.
pub fn cfa_arc_alloc() -> u64 {
    let w: Arc<dyn Worker> = Arc::new(AllocWorker);
    run_arc_worker(&w)
}

struct PureHolder {
    worker: Arc<dyn Worker>,
}

impl PureHolder {
    fn new() -> Self {
        Self {
            worker: Arc::new(PureWorker),
        }
    }

    /// Private field `worker: Arc<dyn Worker>` only ever holds `PureWorker` -> allocation-free.
    pub fn invoke(&self) -> u64 {
        self.worker.run()
    }
}

pub fn make_holder() -> u64 {
    let h = PureHolder::new();
    h.invoke()
}

/// Calls dominated by `core::hint::cold_path()` are marked cold.
pub fn cold_hint_branch(rare: bool) -> u64 {
    if rare {
        core::hint::cold_path();
        *Box::new(99u64)
    } else {
        1
    }
}

/// Calls after the `cold_path()` branch merges back into the hot path stay hot.
pub fn hot_after_cold_hint_merge(rare: bool) -> Box<u64> {
    if rare {
        core::hint::cold_path();
    }
    Box::new(7u64)
}

/// The hints of the standard library weigh branches and mark no failure: the stable sort
/// allocates its buffer behind `likely(len <= 20)`, for every slice longer than 20 elements, so
/// the allocation stays hot (kyle-elliott/heapguard#31).
pub fn sort_large(v: &mut [u64]) {
    v.sort();
}
