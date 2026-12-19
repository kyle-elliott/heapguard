//! The rules of the user (`--assume-alloc-free`, `--custom-allocator`): a rule that matches no
//! function in any crate of the run is reported.

use super::cli_bin;
use std::fs;
use std::process::Command;

/// A rule of `--assume-alloc-free` or `--custom-allocator` that matches no function in any crate
/// of the run warns, and one that matches in only one of the crates does not, also where it names
/// a function or a caller of that crate after the name of the crate.
#[test]
fn cli_rules_that_match_no_function_warn() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    for (member, lib) in [
        ("one", "pub fn one() -> usize {\n    1\n}\n"),
        (
            "two",
            "pub fn arena_alloc() -> usize {\n    2\n}\n\n\
             fn helper() -> usize {\n    3\n}\n\n\
             pub fn run() -> usize {\n    arena_alloc() + helper()\n}\n",
        ),
    ] {
        fs::create_dir_all(root.join(member).join("src")).unwrap();
        fs::write(
            root.join(member).join("Cargo.toml"),
            format!("[package]\nname = \"{member}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
        )
        .unwrap();
        fs::write(root.join(member).join("src/lib.rs"), lib).unwrap();
    }
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"one\", \"two\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    let out = Command::new(cli_bin())
        .args(["check", "--mode", "deep", "--workspace", "--format", "json"])
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .args([
            "--assume-alloc-free",
            "nope::f",
            "--assume-alloc-free",
            "helper",
        ])
        .args(["--custom-allocator", "nope::alloc"])
        .args(["--custom-allocator", "two::arena_alloc"])
        .output()
        .expect("run cargo-heapguard check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "`check` runs:\n{stderr}");
    let warnings: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("heapguard: warning:"))
        .collect();
    assert_eq!(
        warnings,
        [
            "heapguard: warning: --assume-alloc-free `nope::f` matched no function in any \
             analyzed crate",
            "heapguard: warning: --custom-allocator `nope::alloc` matched no function in any \
             analyzed crate",
        ],
        "{stderr}"
    );
}
