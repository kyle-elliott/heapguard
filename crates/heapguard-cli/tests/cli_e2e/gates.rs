//! The gates of hot paths: allocation-free assertions, cold paths, generic calls and the
//! assumptions of `--assume-alloc-free`.

use super::cli_bin;
use std::fs;
use std::path::Path;
use std::process::Command;

/// kyle-elliott/heapguard#89: a generic function holds `--assert-alloc-free` under its condition,
/// the trait-method call through its type parameter, when each of its instances is
/// allocation-free, and prints the condition; kyle-elliott/heapguard#3: it fails when one of its
/// instances allocates through the condition, whose card shows the impl. A condition that only
/// the way to an `Err` return reaches is cold: `--ignore-cold` leaves it and the cold allocation
/// of the instance out. kyle-elliott/heapguard#24: an incomplete function names the call that
/// makes it incomplete, also when its primary witness is a known allocation.
#[test]
fn cli_generic_body_holds_under_its_conditions_and_its_instances() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"generic_repro\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        r"pub trait Source { fn size(&self) -> usize; }

/// Allocation-free if `<S as Source>::size` is.
pub fn generic_size<S: Source>(source: &S) -> usize { source.size() }

pub struct Heap;
impl Source for Heap { fn size(&self) -> usize { vec![1u8, 2, 3].len() } }

pub struct Stack;
impl Source for Stack { fn size(&self) -> usize { 3 } }

pub fn heap_size() -> usize { generic_size(&Heap) }

pub fn stack_size() -> usize { generic_size(&Stack) }

/// Allocates, and calls `size` through `dyn Source`.
pub fn boxed_dyn_size(source: &dyn Source) -> usize { vec![0u8; 4].len() + source.size() }

pub fn calls_boxed_dyn_size(source: &dyn Source) -> usize {
    boxed_dyn_size(source)
}

/// Allocation-free if `<S as Source>::size` is, and so is its only instance.
pub fn stack_only<S: Source>(source: &S) -> usize { source.size() + 1 }

pub fn stack_only_size() -> usize { stack_only(&Stack) }

/// Calls `size` only on the way to an `Err` return.
pub fn checked<S: Source>(source: &S, n: usize) -> Result<usize, usize> {
    if n == 0 {
        return Err(source.size());
    }
    Ok(n)
}

pub fn checked_heap(n: usize) -> Result<usize, usize> { checked(&Heap, n) }
",
    )
    .unwrap();
    let manifest = root.join("Cargo.toml");
    let check_with = |args: &[&str]| {
        Command::new(cli_bin())
            .args(["check", "--mode", "deep", "--manifest-path"])
            .arg(&manifest)
            .args(["--format", "json"])
            .args(args)
            .output()
            .expect("run cargo-heapguard check")
    };
    let check = |query: &str| check_with(&["--assert-alloc-free", query]);

    let generic = check_with(&[
        "--assert-alloc-free",
        "generic_size",
        "--assert-alloc-free",
        "stack_only",
        "--assert-alloc-free",
        "checked",
    ]);
    assert!(
        !generic.status.success(),
        "generic_size::<Heap> allocates through `S::size`: it must fail --assert-alloc-free"
    );
    let generic_stderr = String::from_utf8_lossy(&generic.stderr);
    assert!(
        generic_stderr.contains(
            "FAILED allocation-free assertion for `generic_repro::generic_size::<S>`: it is \
             allocation-free if `<S as Source>::size` is, and 1 of its 2 analyzed instances"
        ) && generic_stderr.contains("generic_repro::generic_size::<Heap>"),
        "expected the condition of the body and its allocating instance, got:\n{generic_stderr}"
    );
    assert!(
        generic_stderr.contains(
            "heapguard: `generic_repro::stack_only::<S>` is allocation-free if `<S as Source>::size` \
             is\n"
        ) && !generic_stderr.contains("FAILED allocation-free assertion for `generic_repro::stack_only"),
        "`stack_only::<Stack>` is allocation-free, so `stack_only` holds:\n{generic_stderr}"
    );
    assert!(
        generic_stderr.contains(
            "FAILED allocation-free assertion for `generic_repro::checked::<S>`: it is \
             allocation-free if `<S as Source>::size` is, and 1 of its 1 analyzed instances"
        ),
        "`checked::<Heap>` allocates on its way to `Err`:\n{generic_stderr}"
    );
    let report: serde_json::Value = serde_json::from_slice(&generic.stdout).unwrap();
    let checked = report["crates"][0]["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == "checked::<S>")
        .unwrap_or_else(|| panic!("no `checked::<S>` in {report}"));
    assert_eq!(
        (
            &checked["conditions"][0]["cold"],
            &checked["hot_allocation_free"]
        ),
        (&serde_json::json!(true), &serde_json::json!(true)),
        "only the way to `Err` reaches the condition: {checked}"
    );
    let cold = check_with(&["--ignore-cold", "--assert-alloc-free", "checked"]);
    let cold_stderr = String::from_utf8_lossy(&cold.stderr);
    assert!(
        cold.status.success() && !cold_stderr.contains("allocation-free if"),
        "on hot paths `checked` and `checked::<Heap>` are allocation-free without a condition:\n\
         {cold_stderr}"
    );

    let heap = check("heap_size");
    assert!(
        !heap.status.success(),
        "heap_size reaches `<Heap as Source>::size`, which allocates"
    );
    let heap_stderr = String::from_utf8_lossy(&heap.stderr);
    assert!(
        heap_stderr.contains("<Heap as Source>::size"),
        "expected the concrete impl in the witness of heap_size, got:\n{heap_stderr}"
    );

    let stack = check("stack_size");
    assert!(
        stack.status.success(),
        "stack_size resolves to `<Stack as Source>::size`, which allocates nothing:\n{}",
        String::from_utf8_lossy(&stack.stderr)
    );

    // The primary witness is the `vec!` of `boxed_dyn_size`; the unknown witness is the dynamic
    // call, in the JSON report and in the effect card of the failed assertion.
    let mixed = check("calls_boxed_dyn_size");
    assert!(!mixed.status.success());
    let report: serde_json::Value = serde_json::from_slice(&mixed.stdout).unwrap();
    let entry = report["crates"][0]["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == "calls_boxed_dyn_size")
        .unwrap_or_else(|| panic!("no `calls_boxed_dyn_size` in {report}"));
    assert_eq!(entry["effects"]["incomplete"], true);
    assert!(
        entry["primary_witness"].as_array().is_some_and(|frames| {
            frames.len() > 2
                && frames
                    .iter()
                    .all(|frame| !frame.as_str().unwrap_or("").contains("unresolved"))
        }),
        "the primary witness is the allocation of `vec!`: {entry}"
    );
    let unknown = &entry["unknown_witness"];
    assert_eq!(
        unknown["frames"],
        serde_json::json!([
            "calls_boxed_dyn_size",
            "boxed_dyn_size",
            "Source::size (unresolved dynamic dispatch)"
        ]),
        "the unknown witness ends at the dynamic call: {entry}"
    );
    assert_eq!(unknown["condition"], "unresolved dynamic dispatch");
    assert!(
        unknown["locations"][1]
            .as_str()
            .is_some_and(|l| l.contains("lib.rs:17:")),
        "`boxed_dyn_size` makes the dynamic call on line 17: {entry}"
    );
    let mixed_stderr = String::from_utf8_lossy(&mixed.stderr);
    assert!(
        mixed_stderr.contains("Unknown effect witness (unresolved dynamic dispatch):")
            && mixed_stderr.contains("└─ boxed_dyn_size()  at "),
        "expected the unknown witness in the effect card, got:\n{mixed_stderr}"
    );
}

/// The hash map key types of `cli_companions_of_allocating_models`: more hasher closures than one
/// callee has 1-CFA specializations under the `--max-specializations 32` of the test.
const HASHER_CLOSURES: usize = 40;

/// kyle-elliott/heapguard#29: the element clones of `Vec::clone` and the steps of the iterator of
/// `collect` join their caller with their unknowns, while the allocation of the model stays the
/// primary witness. kyle-elliott/heapguard#30: the rehash of a hash map calls its hasher at the call
/// site, so the growth of `HashMap::entry` stays complete for any number of hashers.
#[test]
fn cli_companions_of_allocating_models() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"companions\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    let keys: Vec<String> = (0..HASHER_CLOSURES)
        .map(|i| format!("K{i} count{i}"))
        .collect();
    fs::write(
        root.join("src/lib.rs"),
        format!(
            r"use std::collections::HashMap;

pub struct E(pub Box<dyn Fn() -> u8>);
impl Clone for E {{
    fn clone(&self) -> Self {{
        let tag = (self.0)();
        E(Box::new(move || tag))
    }}
}}

pub fn dup(v: &Vec<E>) -> Vec<E> {{
    v.clone()
}}

pub fn tags(v: &[E]) -> Vec<u8> {{
    v.iter().map(|e| (e.0)()).collect()
}}

macro_rules! counts {{
    ($($key:ident $count:ident),*) => {{$(
        #[derive(PartialEq, Eq, Hash)]
        pub struct $key(pub u64);
        pub fn $count(m: &mut HashMap<$key, u64>, k: u64) {{
            *m.entry($key(k)).or_insert(0) += 1;
        }}
    )*}};
}}
counts!({});
",
            keys.join(", ")
        ),
    )
    .unwrap();
    let out = Command::new(cli_bin())
        .args(["check", "--mode", "deep", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .args(["--format", "json", "--max-specializations", "32"])
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "check failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let functions = report["crates"][0]["functions"].as_array().unwrap();
    let function = |name: &str| {
        functions
            .iter()
            .find(|f| f["key"] == name)
            .unwrap_or_else(|| panic!("no `{name}` in {report}"))
    };

    for (name, model_frame) in [
        ("dup", "RawVec::with_capacity_in"),
        ("tags", "FromIterator::from_iter"),
    ] {
        let entry = function(name);
        assert_eq!(
            entry["effects"]["incomplete"], true,
            "`{name}` calls through `dyn Fn` in a companion of its model: {entry}"
        );
        assert!(
            entry["primary_witness"]
                .as_array()
                .is_some_and(|frames| frames.iter().any(|frame| frame == model_frame)),
            "the allocation of the model of `{name}` stays the primary witness: {entry}"
        );
        assert_eq!(
            entry["unknown_witness"]["condition"], "unresolved dynamic dispatch",
            "the unknown witness of `{name}` ends at the `dyn Fn` call: {entry}"
        );
    }

    for i in 0..HASHER_CLOSURES {
        let entry = function(&format!("count{i}"));
        assert_eq!(
            entry["effects"]["incomplete"], false,
            "the rehash of `HashMap<K{i}, u64>` resolves its hasher: {entry}"
        );
    }
}

/// kyle-elliott/heapguard#4: a workspace member analyzed only as a dependency stays in the report of
/// every run, and a quiet (`--format json`) run prints no warnings that cargo replays from an
/// earlier run (here those of `ext`, a path dependency outside the workspace, which stays fresh).
/// kyle-elliott/heapguard#9: a configured cargo `build-dir` does not make a repeat run skip the lint.
#[test]
fn cli_warm_runs_keep_dependency_members_and_stay_quiet() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\nexclude = [\"ext\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join(".cargo")).unwrap();
    fs::write(
        root.join(".cargo/config.toml"),
        "[build]\nbuild-dir = \"{workspace-root}/target/build\"\n",
    )
    .unwrap();
    for (name, dep, body) in [
        (
            "ext",
            "",
            "pub fn ext(x: u64) -> u64 { let unused = x; 1 }\n",
        ),
        (
            "a",
            "ext",
            "pub fn boxed(x: u64) -> Box<u64> { Box::new(ext::ext(x)) }\n",
        ),
        (
            "b",
            "a",
            "pub fn via_b(x: u64) -> Box<u64> { a::boxed(x) }\n",
        ),
        (
            "c",
            "a",
            "pub fn via_c(x: u64) -> Box<u64> { a::boxed(x) }\n",
        ),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        let deps = if dep.is_empty() {
            String::new()
        } else {
            format!("\n[dependencies]\n{dep} = {{ path = \"../{dep}\" }}\n")
        };
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{deps}"
            ),
        )
        .unwrap();
        fs::write(root.join(name).join("src/lib.rs"), body).unwrap();
    }
    let manifest = root.join("Cargo.toml");
    let run = |package: &str, format: &str| {
        let out_path = root.join(format!("{package}.{format}"));
        let out = Command::new(cli_bin())
            .args(["check", "--mode", "deep", "--manifest-path"])
            .arg(&manifest)
            .args(["-p", package, "--format", format, "-o"])
            .arg(&out_path)
            .output()
            .expect("run cargo-heapguard check");
        assert!(
            out.status.success(),
            "check -p {package} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        (out, out_path)
    };
    let crates = |path: &Path| -> Vec<String> {
        let report: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        report["crates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["crate_name"].as_str().unwrap().to_owned())
            .collect()
    };

    // A terminal run first, so cargo has warnings of `ext` to replay.
    let (summary, _) = run("b", "summary");
    let summary_stderr = String::from_utf8_lossy(&summary.stderr);
    assert!(
        summary_stderr.contains("warning: Heap allocation")
            && summary_stderr.contains("unused variable"),
        "expected the lint's and `ext`'s warnings, got:\n{summary_stderr}"
    );

    let (first, first_path) = run("b", "json");
    assert_eq!(crates(&first_path), ["a", "b"]);
    let quiet_stderr = String::from_utf8_lossy(&first.stderr);
    assert!(
        !quiet_stderr.contains("warning"),
        "a --format json run must not replay cached warnings, got:\n{quiet_stderr}"
    );

    let (_, c_path) = run("c", "json");
    assert_eq!(crates(&c_path), ["a", "c"]);
    let (_, again_path) = run("b", "json");
    assert_eq!(crates(&again_path), ["a", "b"]);
}

/// kyle-elliott/heapguard#5: `--ignore-cold` gates leave out error-path allocations,
/// `--assert-alloc-free` names whole paths (`--assert-alloc-free-prefix` a module), and witness
/// frames carry their source locations. kyle-elliott/heapguard#17: an `async fn` is checked with its
/// coroutine body.
#[test]
fn cli_hot_path_gates_ignore_cold_paths_and_match_whole_paths() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"cold_repro\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        r#"pub mod digits {
    pub fn parse_digit(b: u8) -> Result<u8, String> {
        if b.is_ascii_digit() { Ok(b - b'0') } else { Err(format!("not a digit: {b}")) }
    }

    pub fn parse_pair(a: u8, b: u8) -> Result<u8, String> {
        Ok(parse_digit(a)? * 10 + parse_digit(b)?)
    }
}

pub fn parse_pair_boxed(a: u8, b: u8) -> Result<Box<u8>, String> {
    Ok(Box::new(digits::parse_pair(a, b)?))
}

pub async fn outer(n: usize) -> usize {
    let v = vec![0u8; n];
    v.len()
}

pub async fn async_err(ok: bool) -> Result<u32, String> {
    if !ok {
        return Err(format!("bad {ok}"));
    }
    Ok(1)
}
"#,
    )
    .unwrap();
    let manifest = root.join("Cargo.toml");
    let report_path = root.join("report.json");
    let check = |args: &[&str]| {
        let out = Command::new(cli_bin())
            .args(["check", "--mode", "fast", "--manifest-path"])
            .arg(&manifest)
            .args(["--format", "json", "-o"])
            .arg(&report_path)
            .args(args)
            .output()
            .expect("run cargo-heapguard check");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };

    // The only allocation of `parse_pair` is the `format!` of the error of `parse_digit`.
    let (ok, stderr) = check(&["--assert-alloc-free", "digits::parse_pair"]);
    assert!(!ok, "parse_pair allocates on its error path:\n{stderr}");
    let (ok, stderr) = check(&["--ignore-cold", "--assert-alloc-free", "digits::parse_pair"]);
    assert!(
        ok,
        "--ignore-cold leaves out the error path of parse_pair:\n{stderr}"
    );
    // The crate name and the whole module both name it.
    let (ok, stderr) = check(&[
        "--ignore-cold",
        "--assert-alloc-free",
        "cold_repro::digits::parse_pair",
        "--assert-alloc-free-prefix",
        "digits",
    ]);
    assert!(
        ok,
        "both functions of `digits` allocate only on cold paths:\n{stderr}"
    );
    // A path is not a substring: `dig` names no function.
    let (ok, stderr) = check(&["--ignore-cold", "--assert-alloc-free-prefix", "dig"]);
    assert!(!ok && stderr.contains("matched no functions"), "{stderr}");
    // The `Box` of `parse_pair_boxed` is on the path that succeeds.
    let (ok, stderr) = check(&["--ignore-cold", "--assert-alloc-free", "parse_pair_boxed"]);
    assert!(!ok, "parse_pair_boxed allocates on its hot path:\n{stderr}");
    assert!(
        stderr.contains("std::boxed::Box::<u8>::new()") && stderr.contains("  at src"),
        "expected the hot witness with source locations, got:\n{stderr}"
    );
    // The `vec!` of `outer` runs in its coroutine body; the item only builds the future.
    let (ok, stderr) = check(&["--assert-alloc-free", "outer"]);
    assert!(
        !ok && stderr.contains("outer::{closure#0}()"),
        "outer allocates in its body:\n{stderr}"
    );
    // The body of `async_err` allocates only for its `Err`.
    let (ok, stderr) = check(&["--assert-alloc-free", "async_err"]);
    assert!(!ok, "async_err allocates on its error path:\n{stderr}");
    let (ok, stderr) = check(&["--ignore-cold", "--assert-alloc-free", "async_err"]);
    assert!(ok, "the error path of async_err is cold:\n{stderr}");

    // The JSON report: cold diagnostics are flagged (and left out with `--ignore-cold`), and
    // each witness frame of a function body has its location.
    let (ok, _) = check(&[]);
    assert!(ok);
    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    let krate = &report["crates"][0];
    let function = |name: &str| {
        krate["functions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["key"] == name)
            .unwrap_or_else(|| panic!("no `{name}` in {krate}"))
            .clone()
    };
    let pair = function("digits::parse_pair");
    assert_eq!(pair["allocation_free"], false);
    assert_eq!(pair["hot_allocation_free"], true);
    assert_eq!(function("parse_pair_boxed")["hot_allocation_free"], false);
    let locations = pair["primary_witness_locations"].as_array().unwrap();
    assert!(
        locations[1]
            .as_str()
            .is_some_and(|l| l.starts_with("src") && l.contains("lib.rs:3:")),
        "the frame of parse_digit is at its `format!`: {pair}"
    );
    let diagnostics = krate["diagnostics"].as_array().unwrap();
    assert!(diagnostics.iter().any(|d| d["cold"] == true));
    assert!(diagnostics.iter().any(|d| d["cold"] == false));
    let (ok, _) = check(&["--ignore-cold"]);
    assert!(ok);
    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    assert!(
        report["crates"][0]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["cold"] == false),
        "--ignore-cold leaves cold diagnostics out of the report"
    );
}

/// kyle-elliott/heapguard#6: `--assume-alloc-free` trusts one call site (by its caller or its line) or
/// one generic instance, and leaves the other calls of the same function to the analysis.
#[test]
fn cli_assume_alloc_free_trusts_one_call_site_or_one_instance() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"assume_repro\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        r"pub fn bytes(input: &[u8]) -> Vec<u8> {
    input.iter().copied().collect()
}

pub fn text(input: &str) -> String {
    input.chars().collect()
}

pub fn checked(input: &[u8]) -> Result<u8, Vec<u8>> {
    match input.first() {
        Some(&b) => Ok(b),
        None => Err(input.iter().copied().collect()),
    }
}
",
    )
    .unwrap();
    let manifest = root.join("Cargo.toml");
    let passes = |assume: &str, assert: &str| {
        Command::new(cli_bin())
            .args(["check", "--mode", "deep", "--manifest-path"])
            .arg(&manifest)
            .args(["--format", "json", "--assume-alloc-free", assume])
            .args(["--assert-alloc-free", assert])
            .output()
            .expect("run cargo-heapguard check")
            .status
            .success()
    };
    let chars_collect =
        "<std::str::Chars<'_> as std::iter::Iterator>::collect::<std::string::String>";

    assert!(passes("Iterator::collect@checked", "checked"));
    assert!(
        !passes("Iterator::collect@checked", "bytes"),
        "a rule of the calls of `checked` must not trust the `collect` of `bytes`"
    );
    assert!(passes("collect@src/lib.rs:12", "checked"));
    assert!(
        !passes("collect@src/lib.rs:11", "checked"),
        "a rule of line 11 must not trust the call on line 12"
    );
    assert!(passes(chars_collect, "text"));
    assert!(
        !passes(chars_collect, "bytes"),
        "a rule of the `String` instance must not trust the `Vec<u8>` instance"
    );
}

/// A call of several functions past `--max-recursion` is unknown: in `run::<u8>`, the call of
/// the table reaches `free_len` and `run::<Vec<u8>>`, which recurs on `run::<u8>` with a larger
/// type argument and is not entered under `--max-recursion 0`, and the call must not keep only
/// `free_len`.
#[test]
fn cli_recursion_limit_leaves_a_call_of_several_functions_unknown() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"recursion_repro\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        r"trait Len { fn len(n: usize) -> usize; }
impl Len for u8 { fn len(n: usize) -> usize { n } }
impl Len for Vec<u8> { fn len(n: usize) -> usize { vec![0u8; n].len() } }

fn free_len(_at: usize, n: usize) -> usize { n }
static OPS: [fn(usize, usize) -> usize; 2] = [run::<Vec<u8>>, free_len];

fn run<T: Len>(at: usize, n: usize) -> usize { T::len(n) + (OPS[at])(at, n) }

pub fn entry(at: usize) -> usize { run::<u8>(at, 3) }
",
    )
    .unwrap();
    let out = Command::new(cli_bin())
        .args(["check", "--mode", "deep", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .args(["--format", "json", "--max-recursion", "0"])
        .args(["--assert-alloc-free", "entry"])
        .output()
        .expect("run cargo-heapguard check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("FAILED allocation-free assertion for `recursion_repro::entry`")
            && stderr.contains("polymorphic recursion limit reached"),
        "`run::<Vec<u8>>` lies past the recursion limit, so `entry` is not allocation-free:\n\
         {stderr}"
    );
}

/// A failed assertion prints the effect card of each crate that holds the function once: the
/// library and the binary of a package that share a module are two crates, the binary labeled
/// `(bin)`.
#[test]
fn cli_failed_assertion_prints_the_card_of_the_library_and_of_the_binary() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"twin\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/util.rs"),
        "pub fn boxed(x: u64) -> Box<u64> { Box::new(x) }\n",
    )
    .unwrap();
    fs::write(root.join("src/lib.rs"), "pub mod util;\n").unwrap();
    fs::write(
        root.join("src/main.rs"),
        "mod util;\n\nfn main() { let _ = util::boxed(1); }\n",
    )
    .unwrap();
    let out = Command::new(cli_bin())
        .args(["check", "--mode", "deep", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .args(["--format", "json", "--assert-alloc-free", "util::boxed"])
        .output()
        .expect("run cargo-heapguard check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "`util::boxed` allocates:\n{stderr}");
    for card in ["\ntwin::util::boxed\n", "\ntwin (bin)::util::boxed\n"] {
        assert_eq!(
            stderr.matches(card).count(),
            1,
            "the card of `{}` once:\n{stderr}",
            card.trim()
        );
    }
}

/// kyle-elliott/heapguard#25: `http::HeaderMap::with_capacity(0)` allocates nothing, though the body
/// of `with_capacity` allocates for a non-zero capacity.
#[test]
fn cli_header_map_with_zero_capacity_is_allocation_free() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"http\", \"app\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for (name, deps, lib) in [
        (
            "http",
            "",
            r"pub mod header {
    pub struct HeaderMap<T = u8> {
        entries: Vec<T>,
    }

    impl<T> HeaderMap<T> {
        pub fn with_capacity(capacity: usize) -> HeaderMap<T> {
            let entries = if capacity == 0 { Vec::new() } else { Vec::with_capacity(capacity) };
            HeaderMap { entries }
        }
    }
}

pub use header::HeaderMap;
",
        ),
        (
            "app",
            "http = { path = \"../http\" }\n",
            r"pub fn empty() -> http::HeaderMap { http::HeaderMap::with_capacity(0) }

pub fn sized(n: usize) -> http::HeaderMap { http::HeaderMap::with_capacity(n) }
",
        ),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n{deps}"
            ),
        )
        .unwrap();
        fs::write(root.join(name).join("src/lib.rs"), lib).unwrap();
    }
    let manifest = root.join("Cargo.toml");
    let passes = |query: &str| {
        Command::new(cli_bin())
            .args(["check", "--mode", "fast", "--workspace", "--manifest-path"])
            .arg(&manifest)
            .args(["--format", "json", "--assert-alloc-free", query])
            .output()
            .expect("run cargo-heapguard check")
            .status
            .success()
    };

    assert!(passes("empty"), "`with_capacity(0)` allocates nothing");
    assert!(
        !passes("sized"),
        "`with_capacity(n)` allocates for a non-zero `n`"
    );
}

/// kyle-elliott/heapguard#7: a call through a function pointer of a `static` table of another crate
/// resolves to the functions of its initializer, and to none past `--max-fn-targets`.
#[test]
fn cli_static_fn_table_of_a_dependency_resolves_within_the_bound() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"plans\", \"decoder\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for (name, deps, lib) in [
        (
            "plans",
            "",
            r"pub struct Plan {
    pub readers: &'static [fn(&[u8]) -> u64],
}

pub static PLAN: Plan = Plan { readers: &[read_a, read_b] };

fn read_a(bytes: &[u8]) -> u64 { u64::from(bytes[0]) }

fn read_b(bytes: &[u8]) -> u64 { bytes.len() as u64 }

pub fn walk(plan: &Plan, bytes: &[u8], at: usize) -> u64 { (plan.readers[at])(bytes) }
",
        ),
        (
            "decoder",
            "plans = { path = \"../plans\" }\n",
            r"pub fn head(bytes: &[u8], at: usize) -> u64 { plans::walk(&plans::PLAN, bytes, at) }
",
        ),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n{deps}"
            ),
        )
        .unwrap();
        fs::write(root.join(name).join("src/lib.rs"), lib).unwrap();
    }
    let manifest = root.join("Cargo.toml");
    let head = |extra: &[&str]| {
        Command::new(cli_bin())
            .args(["check", "--mode", "deep", "--workspace", "--manifest-path"])
            .arg(&manifest)
            .args(["--format", "json", "--assert-alloc-free", "head"])
            .args(extra)
            .output()
            .expect("run cargo-heapguard check")
    };

    let resolved = head(&[]);
    assert!(
        resolved.status.success(),
        "`head` reads `read_a` or `read_b` from `PLAN`, which allocate nothing:\n{}",
        String::from_utf8_lossy(&resolved.stderr)
    );
    let bounded = head(&["--max-fn-targets", "1"]);
    assert!(
        !bounded.status.success(),
        "a table of two functions past a bound of one must stay unknown"
    );
    let bounded_stderr = String::from_utf8_lossy(&bounded.stderr);
    assert!(
        bounded_stderr.contains("unresolved function pointer"),
        "expected the unresolved call in the witness, got:\n{bounded_stderr}"
    );
}

/// Cross-crate closed-world resolution in `--mode deep`: upstream private `Vtable` statics,
/// upstream closed `static AtomicPtr` dispatch, and upstream sealed `dyn Trait` CHA all resolve
/// when invoked from a downstream crate.
#[test]
fn cli_upstream_closed_vtable_atomic_ptr_and_sealed_trait_resolve() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"upstream\", \"downstream\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for (name, deps, lib) in [
        (
            "upstream",
            "",
            r"use std::sync::atomic::{AtomicPtr, Ordering};

struct Vtable {
    len_fn: fn(&[u8]) -> usize,
}

static STATIC_VTABLE: Vtable = Vtable { len_fn: slice_len };

fn slice_len(b: &[u8]) -> usize { b.len() }
fn twice_len(b: &[u8]) -> usize { b.len() * 2 }

pub struct Handle {
    vt: &'static Vtable,
}

impl Handle {
    pub fn new() -> Self { Self { vt: &STATIC_VTABLE } }
    pub fn measure(&self, b: &[u8]) -> usize { (self.vt.len_fn)(b) }
}

static DISPATCH: AtomicPtr<()> = AtomicPtr::new(slice_len as *mut ());

pub fn install_fast() {
    DISPATCH.store(twice_len as *mut (), Ordering::Relaxed);
}

pub fn dispatch(b: &[u8]) -> usize {
    let raw = DISPATCH.load(Ordering::Relaxed);
    let f: fn(&[u8]) -> usize = unsafe { std::mem::transmute(raw) };
    f(b)
}

mod private {
    pub trait Sealed {}
    impl Sealed for super::Fast {}
}

pub trait Engine: private::Sealed {
    fn score(&self, x: u32) -> u32;
}

pub struct Fast;

impl Engine for Fast {
    fn score(&self, x: u32) -> u32 { x + 1 }
}

pub fn run_engine(e: &dyn Engine, x: u32) -> u32 { e.score(x) }
",
        ),
        (
            "downstream",
            "upstream = { path = \"../upstream\" }\n",
            r"pub fn check_all(h: &upstream::Handle, e: &dyn upstream::Engine, b: &[u8]) -> usize {
    h.measure(b) + upstream::dispatch(b) + upstream::run_engine(e, 1) as usize
}
",
        ),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n{deps}"
            ),
        )
        .unwrap();
        fs::write(root.join(name).join("src/lib.rs"), lib).unwrap();
    }
    let manifest = root.join("downstream/Cargo.toml");
    let out = Command::new(cli_bin())
        .args(["check", "--mode", "deep", "--manifest-path"])
        .arg(&manifest)
        .args(["--format", "json", "--assert-alloc-free", "check_all"])
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "upstream closed vtable, AtomicPtr, and sealed trait should all resolve alloc-free:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// kyle-elliott/heapguard#23: `--profile release` analyzes the code that ships, so a function that
/// allocates only under `cfg(debug_assertions)` passes its gate; a repeat run of the profile
/// analyzes the crate again.
#[test]
fn cli_profile_release_leaves_out_debug_assertions_code() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"profile_repro\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        r"#[cfg(debug_assertions)]
pub fn probe() -> Vec<u8> { vec![1] }

#[cfg(not(debug_assertions))]
pub fn probe() -> Vec<u8> { Vec::new() }
",
    )
    .unwrap();
    let manifest = root.join("Cargo.toml");
    let check = |profile: Option<&str>| {
        let mut cmd = Command::new(cli_bin());
        cmd.args(["check", "--mode", "deep", "--manifest-path"])
            .arg(&manifest)
            .args(["--format", "json", "--assert-alloc-free", "probe"]);
        if let Some(profile) = profile {
            cmd.args(["--profile", profile]);
        }
        cmd.output().expect("run cargo-heapguard check")
    };

    assert!(
        !check(None).status.success(),
        "the dev profile keeps the `cfg(debug_assertions)` probe, which allocates"
    );
    for run in ["first", "repeat"] {
        let release = check(Some("release"));
        assert!(
            release.status.success(),
            "{run} release run: the shipped probe allocates nothing:\n{}",
            String::from_utf8_lossy(&release.stderr)
        );
    }
}
