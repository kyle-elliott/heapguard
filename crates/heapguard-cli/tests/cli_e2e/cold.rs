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

/// kyle-elliott/heapguard#99: the `#[cold]` functions and `cold_path()` hints of the standard
/// library and of a dependency outside the workspace weigh branches: hashbrown's `#[cold]` growth
/// of a `HashMap`, the `#[cold]` growth of a table of the dependency and a reserve behind its
/// `cold_path()` run on the path that succeeds, and fail the `--ignore-cold` assertions as the
/// growth of a `Vec` does. A panic and an `Err` that `#[cold]` functions of the dependency make stay
/// cold, in `--mode deep` that walks the dependency and in `--mode cached` that summarizes it.
#[test]
fn cli_ignore_cold_keeps_growth_behind_dependency_cold_hints_hot() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    };
    for (dir, manifest, lib) in [
        (
            "ws",
            package("app") + "[dependencies]\ndep = { path = \"../dep\" }\n",
            r"use std::collections::HashMap;

pub fn extend_map(m: &mut HashMap<u32, u32>, items: &[(u32, u32)]) {
    m.extend(items.iter().copied());
}

pub fn count_word(m: &mut HashMap<u64, u32>, word: u64) {
    *m.entry(word).or_insert(0) += 1;
}

pub fn push_vec(v: &mut Vec<u32>, x: u32) {
    v.push(x);
}

pub fn push_table(t: &mut dep::Table, x: u32) {
    t.push(x);
}

pub fn ensure(v: &mut Vec<u32>, n: usize) {
    dep::ensure(v, n);
}

pub fn get(t: &dep::Table, i: usize) -> u32 {
    t.get(i)
}

pub fn digit(b: u8) -> Result<u8, String> {
    dep::digit(b)
}
",
        ),
        (
            "dep",
            package("dep"),
            r#"pub struct Table {
    slots: Box<[u32]>,
    len: usize,
}

impl Table {
    pub fn push(&mut self, x: u32) {
        if self.len == self.slots.len() {
            self.grow();
        }
        self.slots[self.len] = x;
        self.len += 1;
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self) {
        let mut slots = vec![0; (self.slots.len() * 2).max(4)].into_boxed_slice();
        slots[..self.len].copy_from_slice(&self.slots[..self.len]);
        self.slots = slots;
    }

    pub fn get(&self, i: usize) -> u32 {
        if i >= self.len {
            out_of_range(i, self.len);
        }
        self.slots[i]
    }
}

#[cold]
#[inline(never)]
fn out_of_range(i: usize, len: usize) -> ! {
    let message = format!("index {i} out of range for {len} items");
    panic!("{message}")
}

pub fn digit(b: u8) -> Result<u8, String> {
    if b.is_ascii_digit() {
        Ok(b - b'0')
    } else {
        Err(invalid(b))
    }
}

#[cold]
#[inline(never)]
fn invalid(b: u8) -> String {
    format!("not a digit: {b}")
}

pub fn ensure(v: &mut Vec<u32>, n: usize) {
    if v.capacity() < n {
        core::hint::cold_path();
        v.reserve(n);
    }
}
"#,
        ),
    ] {
        fs::create_dir_all(root.join(dir).join("src")).unwrap();
        fs::write(root.join(dir).join("Cargo.toml"), manifest).unwrap();
        fs::write(root.join(dir).join("src/lib.rs"), lib).unwrap();
    }
    let report_path = root.join("report.json");
    let hot = [
        "extend_map",
        "count_word",
        "push_vec",
        "push_table",
        "ensure",
    ];
    let cold = ["get", "digit"];
    for mode in ["deep", "cached"] {
        let mut cmd = Command::new(cli_bin());
        cmd.args(["check", "--mode", mode, "--ignore-cold", "--manifest-path"])
            .arg(root.join("ws/Cargo.toml"))
            .args(["--format", "json", "-o"])
            .arg(&report_path);
        for function in hot.iter().chain(&cold) {
            cmd.args(["--assert-alloc-free", function]);
        }
        let out = cmd.output().expect("run cargo-heapguard check");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "{mode}: the hot growth fails:\n{stderr}"
        );
        for function in hot {
            assert!(
                stderr.contains(&format!(
                    "FAILED allocation-free assertion for `app::{function}`"
                )),
                "{mode}: `{function}` allocates on its hot path:\n{stderr}"
            );
        }
        let report: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
        for function in cold {
            assert!(
                !stderr.contains(&format!("assertion for `app::{function}`")),
                "{mode}: `{function}` allocates only on its cold path:\n{stderr}"
            );
            let entry = report["crates"][0]["functions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["key"] == function)
                .unwrap_or_else(|| panic!("{mode}: no `{function}` in the report: {report}"));
            assert!(
                entry["allocation_free"] == false && entry["hot_allocation_free"] == true,
                "{mode}: `{function}` allocates only on its cold path: {entry}"
            );
        }
    }
}
