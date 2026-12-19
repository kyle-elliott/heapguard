//! Compiler integration crate (`rustc_private`) for HeapGuard.
//!
//! Isolates all nightly `rustc_*` APIs (MIR traversal, `Instance` resolution,
//! layout queries, and span projection) behind a clean boundary so the core analysis
//! and reporting crates remain compiler-independent.

#![feature(rustc_private)]

#[cfg(test)]
#[expect(
    unused_extern_crates,
    reason = "links the compiler's `rustc_driver` library into the unit tests"
)]
extern crate rustc_driver;

extern crate rustc_abi;
extern crate rustc_attr_ir;
extern crate rustc_data_structures;
extern crate rustc_hashes;
extern crate rustc_hir;
extern crate rustc_hir_pretty;
extern crate rustc_metadata;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;
extern crate rustc_structures;
extern crate rustc_target;

mod assume;
mod cha;
mod cold;
mod extractor;
mod identity;
mod indirect;
mod mir_lower;
mod models;
mod rules;
mod rustc_util;
mod self_check;
mod span;
mod summaries;

#[doc(inline)]
pub use extractor::{ContractBreach, CrateAnalysis, ExportedNames, ExtractorConfig};
#[doc(inline)]
pub use self_check::self_check;
#[doc(inline)]
pub use span::{is_from_derive_macro, project_to_user_span, to_source_span};
#[doc(inline)]
pub use summaries::{SummarySources, dependency_summary_path};
