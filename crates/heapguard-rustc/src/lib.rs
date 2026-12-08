//! Compiler integration crate (`rustc_private`) for HeapGuard.
//!
//! Isolates all nightly `rustc_*` APIs (MIR traversal, `Instance` resolution,
//! layout queries, and span projection) behind a clean boundary so the core analysis
//! and reporting crates remain compiler-independent.

#![feature(rustc_private)]

#[cfg(test)]
#[allow(unused_extern_crates)]
extern crate rustc_driver;

extern crate rustc_attr_ir;
extern crate rustc_hir;
extern crate rustc_middle;
extern crate rustc_span;

pub mod cha;
pub mod cold;
pub mod extractor;
pub mod indirect;
pub mod mir_lower;
pub mod span;

pub use extractor::{CrateAnalysis, ExtractorConfig};
pub use span::{is_from_derive_macro, project_to_user_span, to_source_span};
