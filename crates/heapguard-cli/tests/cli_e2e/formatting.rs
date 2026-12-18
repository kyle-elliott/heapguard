//! The gates of functions that format: `to_string` of a `Display` type and the arguments of
//! `write!`.

use super::cli_bin;
use std::fs;
use std::process::Command;

/// kyle-elliott/heapguard#33: `to_string` of a `Display` type allocates the `String` that it
/// returns, and `write!` runs the `Display` of its argument: `--assert-alloc-free` fails on each.
/// A `Display` that writes only a number to its `Formatter` passes: the owner of the writer pays
/// for its growth. The gates run in the default mode, `cached`.
#[test]
fn cli_to_string_and_write_arguments_fail_the_gate() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"display\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        r#"use std::fmt::{Display, Formatter, Result};

pub struct Rec(pub u32);
impl Display for Rec {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result { write!(f, "rec {}", self.0) }
}

pub fn describe(r: u32) -> String { Rec(r).to_string() }

pub fn io_text(e: &std::io::Error) -> String { e.to_string() }

pub struct Boxed;
impl Display for Boxed {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result { f.write_str(&Box::new("boxed")) }
}

pub struct Outer;
impl Display for Outer {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result { write!(f, "outer {}", Boxed) }
}
"#,
    )
    .unwrap();
    let gate = |names: &[&str]| {
        let mut cmd = Command::new(cli_bin());
        cmd.args(["check", "--manifest-path"])
            .arg(root.join("Cargo.toml"));
        for name in names {
            cmd.args(["--assert-alloc-free", name]);
        }
        cmd.output().expect("run cargo-heapguard check")
    };

    let allocating = ["describe", "io_text", "<Outer as std::fmt::Display>::fmt"];
    let failed = gate(&allocating);
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(
        !failed.status.success(),
        "each of {allocating:?} allocates:\n{stderr}"
    );
    for name in allocating {
        assert!(
            stderr.contains(&format!(
                "FAILED allocation-free assertion for `display::{name}`"
            )),
            "the assertion of `{name}` fails:\n{stderr}"
        );
    }

    let rec = gate(&["<Rec as std::fmt::Display>::fmt"]);
    assert!(
        rec.status.success(),
        "`<Rec as Display>::fmt` only writes a number to its formatter:\n{}",
        String::from_utf8_lossy(&rec.stderr)
    );
}
