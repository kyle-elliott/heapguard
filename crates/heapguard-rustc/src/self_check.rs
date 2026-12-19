//! The self-check that `cargo heapguard doctor` runs in the compiler: the rules of HeapGuard that
//! depend on the toolchain, verified on the crates that a generated crate loads.

use crate::identity::check_std_spelling;
use heapguard_report::SelfCheckReport;
use rustc_middle::ty::TyCtxt;

/// Runs every check of the self-check on the crates that `tcx` loads.
#[must_use]
pub fn self_check(tcx: TyCtxt<'_>) -> SelfCheckReport {
    SelfCheckReport {
        checks: vec![check_std_spelling(tcx)],
    }
}
