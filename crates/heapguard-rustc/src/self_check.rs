//! The self-check that `cargo heapguard doctor` runs in the compiler: the rules of HeapGuard that
//! depend on the toolchain, verified on the crates that a generated crate loads.

use crate::identity::check_std_spelling;
use crate::models::{check_c_library_data, check_signature_guard, check_specs};
use heapguard_report::SelfCheckReport;
use rustc_middle::ty::TyCtxt;

/// Runs every check of the self-check on the crates that `tcx` loads.
#[must_use]
pub fn self_check(tcx: TyCtxt<'_>) -> SelfCheckReport {
    SelfCheckReport {
        checks: vec![
            check_std_spelling(tcx),
            check_specs(tcx),
            check_signature_guard(tcx),
            check_c_library_data(tcx),
        ],
    }
}
