//! The identity of the crate under analysis: its package and the kind of its target, from what
//! Cargo tells each compilation. It names the report and the summary cache of the crate.

use heapguard_report::TargetKind;
use rustc_hash::FxHashMap;
use rustc_session::Session;
use std::env;
use std::fs;
use std::path::PathBuf;

/// The variable in which Cargo gives each compilation the name of its package.
const PACKAGE_ENV: &str = "CARGO_PKG_NAME";
/// The variable that Cargo sets for the compilation of a binary or an example, unit tests included.
const BIN_NAME_ENV: &str = "CARGO_BIN_NAME";
/// The variable that Cargo sets for the compilation of an integration test or a bench.
const TARGET_TMPDIR_ENV: &str = "CARGO_TARGET_TMPDIR";

/// The package of the local crate `crate_name`: the one that Cargo names, else (rustc run without
/// Cargo) the crate itself.
pub(crate) fn local_package(crate_name: &str) -> String {
    env::var(PACKAGE_ENV).unwrap_or_else(|_| crate_name.to_owned())
}

/// The kind of the target of the local crate. `examples_and_benches` lists the kind of each
/// example and bench of the workspace by the canonical path of its root file: Cargo compiles an
/// example as a binary, setting [`BIN_NAME_ENV`] for both, and a bench as an integration test,
/// setting [`TARGET_TMPDIR_ENV`] for both. Without Cargo, a crate with a `main` (`is_bin`) is a
/// binary. `--test` makes the crate of a library, a binary or an example its unit tests.
pub(crate) fn local_target_kind(
    sess: &Session,
    is_bin: bool,
    examples_and_benches: &FxHashMap<PathBuf, TargetKind>,
) -> TargetKind {
    let test = sess.opts.test;
    listed_kind(sess, examples_and_benches)
        .unwrap_or_else(|| {
            if env::var_os(BIN_NAME_ENV).is_some() {
                TargetKind::Bin
            } else if env::var_os(TARGET_TMPDIR_ENV).is_some() {
                TargetKind::Test
            } else if is_bin && !test {
                TargetKind::Bin
            } else {
                TargetKind::Lib
            }
        })
        .with_test_harness(test)
}

/// The kind that `examples_and_benches` lists for the root file of the local crate, if any.
fn listed_kind(
    sess: &Session,
    examples_and_benches: &FxHashMap<PathBuf, TargetKind>,
) -> Option<TargetKind> {
    if examples_and_benches.is_empty() {
        return None;
    }
    let root = fs::canonicalize(sess.io.input.opt_path()?).ok()?;
    examples_and_benches.get(&root).copied()
}
