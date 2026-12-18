//! The gates of functions that format: `to_string` of a `Display` type, the arguments of
//! `write!` and the writers that it writes into.

use super::cli_bin;
use super::output::{check_package, functions};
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

/// A dependency that builds with `opt-level = 3` inlines `Formatter::write_fmt` into its
/// `Display`, which then writes to the writer of the formatter itself: like the methods of the
/// formatter, that write is paid for by the owner of the writer. A panic message that formats
/// such a value passes the gate; `to_string` of it fails, for the `String` that it grows.
#[test]
fn cli_inlined_formatter_writes_of_an_optimized_dependency() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("idlib/src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"inlined\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
         [dependencies]\nidlib = { path = \"idlib\" }\n\n[workspace]\nexclude = [\"idlib\"]\n\n\
         [profile.dev.package.idlib]\nopt-level = 3\n",
    )
    .unwrap();
    fs::write(
        root.join("idlib/Cargo.toml"),
        "[package]\nname = \"idlib\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("idlib/src/lib.rs"),
        r#"pub struct Plain(pub u32);

impl std::fmt::Display for Plain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "p{}", self.0) }
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        r#"pub fn check_plain(ok: bool, id: &idlib::Plain) { assert!(ok, "edge {id} has been removed"); }

pub fn show(id: &idlib::Plain) -> String { id.to_string() }
"#,
    )
    .unwrap();
    let gate = |name: &str| {
        Command::new(cli_bin())
            .args(["check", "--mode", "deep", "--manifest-path"])
            .arg(root.join("Cargo.toml"))
            .args(["--assert-alloc-free", name])
            .output()
            .expect("run cargo-heapguard check")
    };

    let check = gate("check_plain");
    assert!(
        check.status.success(),
        "`check_plain` formats `Plain` into the panic message only:\n{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let show = gate("show");
    assert!(
        !show.status.success(),
        "`show` grows the `String` of `to_string`:\n{}",
        String::from_utf8_lossy(&show.stderr)
    );
}

/// kyle-elliott/heapguard#57: `write!` into a writer other than a `String` calls `fmt::write`,
/// which has the effects of the writes into that writer, also into the adapter that
/// `io::Write::write_fmt` builds over a `Vec<u8>`, and of the formatting of its arguments. Each
/// of these functions allocates, and the report knows every call that it makes.
#[test]
fn cli_write_into_a_writer_is_complete() {
    let source = r#"use std::fmt::Write as _;

pub struct Counter(pub usize);
impl std::fmt::Write for Counter {
    fn write_str(&mut self, s: &str) -> std::fmt::Result { self.0 += s.len(); Ok(()) }
}

pub struct Collect(pub Vec<u8>);
impl std::fmt::Write for Collect {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

pub struct Boxed;
impl std::fmt::Display for Boxed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&Box::new("b")) }
}

pub fn collect(x: u32) -> usize {
    let mut out = Collect(Vec::new());
    let _ = write!(out, "x = {x}");
    out.0.len()
}

pub fn to_vec(v: &mut Vec<u8>, x: u32) {
    use std::io::Write as _;
    let _ = write!(v, "x = {x}");
}

pub fn count_boxed() -> usize {
    let mut counter = Counter(0);
    let _ = write!(counter, "{}", Boxed);
    counter.0
}
"#;
    let (report, stderr) = check_package("sinks", source, &[]);
    let rows = [
        ("collect", "a `fmt::Write` that grows a `Vec`"),
        ("to_vec", "an `io::Write` into a `Vec<u8>`"),
        (
            "count_boxed",
            "a counting writer with an allocating argument",
        ),
    ];
    for (name, writer) in rows {
        let entry = functions(&report)
            .iter()
            .find(|f| f["display_name"] == name)
            .unwrap_or_else(|| panic!("no `{name}` in {report}\n{stderr}"));
        assert_eq!(
            entry["allocation_free"], false,
            "`{name}` writes into {writer}, which allocates: {entry}"
        );
        assert_eq!(
            entry["effects"]["incomplete"], false,
            "`{name}` writes into {writer}, which is complete: {entry}"
        );
    }
}
