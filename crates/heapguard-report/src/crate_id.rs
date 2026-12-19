//! The identity of a crate that the lint analyzes: its package, its crate name and the kind of the
//! target that it compiles. It names the report and the summary cache of the crate, and tells the
//! crate apart in the tables.

use serde::{Deserialize, Serialize};

/// The end of the name of the summary cache of a crate, after its stable crate id
/// ([`CrateId::cache_file_name`]).
const CACHE_FILE_SUFFIX: &str = ".cache.json";

/// The stable crate id in the name of a summary cache of [`CrateId::cache_file_name`].
pub(crate) fn cache_file_crate_id(file_name: &str) -> Option<u64> {
    let (_, id) = file_name
        .strip_suffix(CACHE_FILE_SUFFIX)?
        .rsplit_once('.')?;
    u64::from_str_radix(id, 16).ok()
}

/// The kind of the target of a package that a crate compiles, as Cargo names targets, with the
/// unit tests of a library, a binary or an example: `cargo check --tests` compiles their test
/// harness beside them. Crates of two kinds may share a name: the library and the binary of
/// `src/lib.rs` and `src/main.rs`, a binary and an example, an integration test and a bench.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    /// A library, a procedural macro included.
    #[default]
    Lib,
    /// The unit tests of the library.
    LibTest,
    /// A binary.
    Bin,
    /// The unit tests of a binary.
    BinTest,
    /// An example.
    Example,
    /// The unit tests of an example (`test = true`).
    ExampleTest,
    /// An integration test.
    Test,
    /// A bench.
    Bench,
}

impl TargetKind {
    /// The kind of the crate that a target of this kind compiles with its test harness
    /// (`--test`) when `test`: the unit tests of a library, a binary or an example. An integration
    /// test or a bench compiles once, with its harness or without it.
    #[must_use]
    pub const fn with_test_harness(self, test: bool) -> Self {
        match self {
            Self::Lib if test => Self::LibTest,
            Self::Bin if test => Self::BinTest,
            Self::Example if test => Self::ExampleTest,
            kind => kind,
        }
    }

    /// The name of the kind in the JSON files and in their file names: `lib`, `lib_test`, ...
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Lib => "lib",
            Self::LibTest => "lib_test",
            Self::Bin => "bin",
            Self::BinTest => "bin_test",
            Self::Example => "example",
            Self::ExampleTest => "example_test",
            Self::Test => "test",
            Self::Bench => "bench",
        }
    }

    /// The name of the kind in the tables: `lib test` for `lib_test`.
    const fn label(self) -> &'static str {
        match self {
            Self::LibTest => "lib test",
            Self::BinTest => "bin test",
            Self::ExampleTest => "example test",
            kind => kind.name(),
        }
    }
}

/// The crate of a report or a summary cache: the package that it belongs to, its crate name and
/// the kind of its target. The members of a workspace have distinct package names, and the targets
/// of one kind of a package distinct names, so no two targets of a run have the same identity. A
/// target that Cargo compiles twice, for a procedural macro or a build script as well as for the
/// code that runs, has one identity; the stable crate ids of its compilations differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CrateId<'a> {
    /// The name of the crate, as the compiler writes it (`-` as `_`).
    pub crate_name: &'a str,
    /// The name of the package.
    pub package: &'a str,
    /// The kind of the target.
    pub target_kind: TargetKind,
}

impl CrateId<'_> {
    /// The name of the JSON report of the crate: `<package>.<crate>.<target kind>.report.json`.
    /// No package or crate name holds a `.`.
    pub(crate) fn report_file_name(self) -> String {
        format!(
            "{}.{}.{}.report.json",
            self.package,
            self.crate_name,
            self.target_kind.name()
        )
    }

    /// The name of the summary cache of the compilation of the crate with the stable crate id
    /// `stable_crate_id`: `<package>.<crate>.<target kind>.<stable crate id>.cache.json`. Cargo
    /// compiles a member twice when a procedural macro or a build script uses it as well as the
    /// code that runs, and each crate reads the cache of the compilation that it links to.
    pub(crate) fn cache_file_name(self, stable_crate_id: u64) -> String {
        format!(
            "{}.{}.{}.{stable_crate_id:016x}{CACHE_FILE_SUFFIX}",
            self.package,
            self.crate_name,
            self.target_kind.name()
        )
    }

    /// The name of the crate in the tables, among the crates of its report: the crate name, with
    /// its package when another crate of that name and kind belongs to another package, and with
    /// its kind when it is no library and another crate of that name is of another kind
    /// (`shared (a1)`, `p (bin)`).
    pub(crate) fn label<'c>(self, crates: impl IntoIterator<Item = CrateId<'c>>) -> String {
        let (mut other_package, mut other_kind) = (false, false);
        for other in crates
            .into_iter()
            .filter(|other| other.crate_name == self.crate_name)
        {
            if other.target_kind == self.target_kind {
                other_package |= other.package != self.package;
            } else {
                other_kind = true;
            }
        }
        let name = self.crate_name;
        let kind = self.target_kind.label();
        match (
            other_package,
            other_kind && self.target_kind != TargetKind::Lib,
        ) {
            (false, false) => name.to_owned(),
            (true, false) => format!("{name} ({})", self.package),
            (false, true) => format!("{name} ({kind})"),
            (true, true) => format!("{name} ({}, {kind})", self.package),
        }
    }
}
