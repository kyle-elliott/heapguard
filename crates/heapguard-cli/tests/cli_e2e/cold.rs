//! The cold paths of the hot-path gates: the `--ignore-cold` report, `--deny-alloc` and the
//! allocation-free assertions agree on which allocations are cold.

use super::cli_bin;
use std::fs;
use std::process::Command;

/// kyle-elliott/heapguard#36: `--ignore-cold --deny-alloc` agrees with `--ignore-cold
/// --assert-alloc-free`: the allocation of a `#[cold]` function, and a call that reaches it only
/// through a wrapper that drops its `Vec` on the hot path, are cold. The drop stays a hot
/// deallocation.
#[test]
fn cli_ignore_cold_gates_agree_on_a_cold_call_behind_a_dropping_wrapper() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"cold_flag\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        r"#[cold]
#[inline(never)]
fn slow() -> Vec<u32> {
    Vec::with_capacity(64)
}

fn helper(flag: bool) -> usize {
    if flag { slow().len() } else { 0 }
}

pub fn caller(flag: bool) -> usize {
    helper(flag)
}
",
    )
    .unwrap();
    let report_path = root.join("report.json");
    for gate in [
        ["--assert-alloc-free", "caller"].as_slice(),
        &["--deny-alloc"],
    ] {
        let out = Command::new(cli_bin())
            .args([
                "check",
                "--mode",
                "fast",
                "--ignore-cold",
                "--manifest-path",
            ])
            .arg(root.join("Cargo.toml"))
            .args(["--format", "json", "-o"])
            .arg(&report_path)
            .args(gate)
            .output()
            .expect("run cargo-heapguard check");
        assert!(
            out.status.success(),
            "`--ignore-cold {}` passes:\n{}",
            gate.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    let krate = &report["crates"][0];
    assert!(
        krate["functions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["key"] == "caller" && f["allocation_free"] == false),
        "`caller` allocates on its cold path: {krate}"
    );
    assert!(
        krate["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["function"] == "helper"
                && d["category"] == "heap_deallocation"
                && d["cold"] == false),
        "the drop of `helper` stays a hot deallocation: {krate}"
    );
}

/// kyle-elliott/heapguard#84: a call whose callee allocates only on a cold path and calls a
/// foreign function on its hot path is a cold allocation; `--ignore-cold` reports the hot unknown
/// at the call instead, and an in-source marker on the caller fails on it.
#[test]
fn cli_ignore_cold_reports_the_hot_unknown_behind_a_cold_allocation() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"cold_unknown\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        r#"unsafe extern "C" {
    fn mystery() -> usize;
}

#[cold]
#[inline(never)]
fn slow(n: usize) -> usize {
    vec![0u8; n].len()
}

fn helper(n: usize) -> usize {
    if n > 1000 {
        return slow(n);
    }
    unsafe { mystery() }
}

/// @heapguard:alloc_free
pub fn top(n: usize) -> usize {
    helper(n)
}
"#,
    )
    .unwrap();
    let report_path = root.join("report.json");
    let check = |format: &[&str]| {
        Command::new(cli_bin())
            .args([
                "check",
                "--mode",
                "fast",
                "--ignore-cold",
                "--manifest-path",
            ])
            .arg(root.join("Cargo.toml"))
            .args(format)
            .output()
            .expect("run cargo-heapguard check")
    };
    let out = check(&["--format", "json", "-o", report_path.to_str().unwrap()]);
    assert!(
        !out.status.success(),
        "the marker on `top` fails:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    let at_top: Vec<_> = report["crates"][0]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["function"] == "top")
        .map(|d| {
            serde_json::json!({
                "category": d["category"],
                "cold": d["cold"],
                "witness": d["witness"],
            })
        })
        .collect();
    assert_eq!(
        at_top,
        [serde_json::json!({
            "category": "heap_unknown_effect",
            "cold": false,
            "witness": ["top", "helper", "mystery", "mystery (FFI)"],
        })],
        "the call of `helper` reports its hot unknown"
    );
    let out = check(&[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Allocation-free violation in `top` · Unknown · FFI boundary"),
        "the marker on `top` fails on the hot unknown:\n{stderr}"
    );
}
