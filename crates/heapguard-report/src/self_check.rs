//! The result of the self-check that `cargo heapguard doctor` runs in the compiler
//! ([`SELF_CHECK_ENV`](crate::SELF_CHECK_ENV)): the rules of HeapGuard that depend on the
//! toolchain, verified on the crates that a generated crate loads.

use crate::json;
use serde::{Deserialize, Serialize};

/// The checks of one self-check run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfCheckReport {
    /// Each check, in the order that it ran.
    pub checks: Vec<SelfCheck>,
}

/// One check of a [`SelfCheckReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfCheck {
    /// What the check verifies (`std spelling`).
    pub name: String,
    /// How many items the check covered.
    pub checked: usize,
    /// Each problem that it found, as a sentence that names the item or the rule.
    pub problems: Vec<String>,
}

json::json_file_methods!(SelfCheckReport);
