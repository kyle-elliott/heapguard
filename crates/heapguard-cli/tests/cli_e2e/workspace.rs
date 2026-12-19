//! Whole-workspace runs: the modes, features, configuration files and diffs.

use super::{cli_bin, create_fixture_workspace};
use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn cli_end_to_end_cached_must_may_sarif_assertions_and_custom_allocator() {
    let ws = create_fixture_workspace();
    let manifest = ws.path().join("Cargo.toml");
    let sarif_path = ws.path().join("out.sarif");

    // 1. Cached mode across 2-crate workspace + SARIF export + allocation-free assertion
    //    `app_bin::calls_free_dep` calls non-generic `dep_lib::pure_add` across crate boundary:
    //    cached mode MUST prove it allocation-free!
    let out = Command::new(cli_bin())
        .args([
            "check",
            "--mode",
            "cached",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--format",
            "sarif",
            "-o",
            sarif_path.to_str().unwrap(),
            "--assert-alloc-free",
            "calls_free_dep",
            "--custom-allocator",
            "dep_lib::my_custom_arena_alloc",
        ])
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "cached check + assert-alloc-free should pass!\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Validate SARIF 2.1.0 output
    let sarif_raw = fs::read_to_string(&sarif_path).expect("read sarif");
    let sarif: serde_json::Value = serde_json::from_str(&sarif_raw).expect("parse sarif");
    assert_eq!(sarif["version"], "2.1.0");
    assert_eq!(sarif["runs"][0]["tool"]["driver"]["name"], "HeapGuard");
    let results = sarif["runs"][0]["results"].as_array().unwrap();
    assert!(!results.is_empty(), "expected SARIF diagnostics");
    // Custom allocator must be detected in `calls_custom_alloc`!
    assert!(
        results.iter().any(|r| r["message"]["text"]
            .as_str()
            .unwrap_or("")
            .contains("my_custom_arena_alloc")),
        "expected custom allocator diagnostic in SARIF results: {results:?}"
    );

    // 2. Inspect `must_box` vs `maybe_box`: verify `Must` vs `May` post-dominator precision!
    let inspect_must = Command::new(cli_bin())
        .args([
            "inspect",
            "must_box",
            "--mode",
            "cached",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "-p",
            "dep_lib",
        ])
        .output()
        .expect("run inspect must_box");
    assert!(inspect_must.status.success());
    let must_stdout = String::from_utf8_lossy(&inspect_must.stdout);
    assert!(
        must_stdout.contains("Heap allocation:   Must"),
        "expected `Heap allocation:   Must` for unconditional Box::new, got:\n{must_stdout}"
    );

    let inspect_may = Command::new(cli_bin())
        .args([
            "inspect",
            "maybe_box",
            "--mode",
            "cached",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "-p",
            "dep_lib",
        ])
        .output()
        .expect("run inspect maybe_box");
    assert!(inspect_may.status.success());
    let may_stdout = String::from_utf8_lossy(&inspect_may.stdout);
    assert!(
        may_stdout.contains("Heap allocation:   May"),
        "expected `Heap allocation:   May` for conditional if-branch Box::new, got:\n{may_stdout}"
    );

    // 3. `--assert-alloc-free calls_alloc_dep` MUST FAIL (non-zero exit)!
    let fail_assert = Command::new(cli_bin())
        .args([
            "check",
            "--mode",
            "cached",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--format",
            "json",
            "--assert-alloc-free",
            "calls_alloc_dep",
        ])
        .output()
        .expect("run failing assert-alloc-free");
    assert!(
        !fail_assert.status.success(),
        "calls_alloc_dep allocates transitively and must fail --assert-alloc-free"
    );

    // 4. `hotspots --format json` in `--mode deep`: the allocating functions, most allocations in
    //    themselves first, then by crate and name; the allocation-free ones are left out.
    let hotspots_path = ws.path().join("out/hotspots.json");
    let hotspots = Command::new(cli_bin())
        .args([
            "hotspots",
            "--mode",
            "deep",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--format",
            "json",
            "-o",
            hotspots_path.to_str().unwrap(),
        ])
        .output()
        .expect("run hotspots --mode deep");
    assert!(
        hotspots.status.success(),
        "hotspots --mode deep failed:\n{}",
        String::from_utf8_lossy(&hotspots.stderr)
    );
    let rows: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&hotspots_path).expect("read hotspots"))
            .expect("parse hotspots");
    let row = |crate_name: &str, function: &str, direct: u64, trans: u64, max_call_edges: u64| {
        serde_json::json!({
            "crate_name": crate_name,
            "is_bin": crate_name == "app_bin",
            "function": function,
            "sites": direct + trans,
            "direct": direct,
            "cond": 0,
            "trans": trans,
            "max_call_edges": max_call_edges,
        })
    };
    assert_eq!(
        rows,
        serde_json::json!([
            row("dep_lib", "maybe_box", 1, 0, 0),
            row("dep_lib", "must_box", 1, 0, 0),
            row("app_bin", "calls_alloc_dep", 0, 1, 1),
            row("app_bin", "main", 0, 1, 2),
        ]),
        "hotspots --format json:\n{rows:#}"
    );
}

#[test]
fn cli_features_config_diff_and_inline_alloc_free() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        r#"[package]
name = "feat_demo"
version = "0.1.0"
edition = "2021"

[features]
default = []
extra = []
"#,
    )
    .unwrap();
    fs::write(
        root.join("heapguard.toml"),
        r#"mode = "fast"
features = ["extra"]
assert_alloc_free = ["pure_extra"]
"#,
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        r#"/// Pure helper guarded by Cargo feature `extra`.
/// @heapguard:alloc_free
#[cfg(feature = "extra")]
pub fn pure_extra(x: u64) -> u64 {
    x.wrapping_mul(3)
}

#[doc(alias = "heapguard::alloc_free")]
pub fn pure_via_doc_alias(x: u64) -> u64 {
    x.wrapping_add(1)
}

pub fn hot_target(x: u64) -> u64 {
    x + 2
}
"#,
    )
    .unwrap();

    let manifest = root.join("Cargo.toml");
    let before_json = root.join("before.json");

    // 1. Auto-discovers `heapguard.toml` (activates `--features extra` + `assert_alloc_free = ["pure_extra"]`),
    //    and both in-source alloc_free markers pass cleanly!
    let pass_out = Command::new(cli_bin())
        .args([
            "check",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--format",
            "json",
            "-o",
            before_json.to_str().unwrap(),
        ])
        .output()
        .expect("run heapguard check with heapguard.toml");
    assert!(
        pass_out.status.success(),
        "heapguard.toml + features + inline alloc_free should pass!\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&pass_out.stdout),
        String::from_utf8_lossy(&pass_out.stderr)
    );

    // 2. Now regress `hot_target` AND violate an in-source `/// @heapguard:alloc_free` marker!
    fs::write(
        root.join("src/lib.rs"),
        r#"/// @heapguard:alloc_free
#[cfg(feature = "extra")]
pub fn pure_extra(x: u64) -> u64 {
    x.wrapping_mul(3)
}

#[doc(alias = "heapguard::alloc_free")]
pub fn pure_via_doc_alias(x: u64) -> u64 {
    let b = Box::new(x);
    *b
}

pub fn hot_target(x: u64) -> u64 {
    let b = Box::new(x);
    *b
}
"#,
    )
    .unwrap();

    let after_json = root.join("after.json");
    let fail_out = Command::new(cli_bin())
        .args([
            "check",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--format",
            "json",
            "-o",
            after_json.to_str().unwrap(),
        ])
        .output()
        .expect("run heapguard check with inline alloc_free violation");
    assert!(
        !fail_out.status.success(),
        "violating #[doc(alias = \"heapguard::alloc_free\")] must fail check!"
    );
    let fail_stderr = String::from_utf8_lossy(&fail_out.stderr);
    assert!(
        fail_stderr.contains("FAILED in-source alloc_free assertion")
            && fail_stderr.contains("pure_via_doc_alias"),
        "expected in-source alloc_free failure message, got:\n{fail_stderr}"
    );

    // 3. `cargo heapguard diff before.json after.json --fail-on-regression` catches regressions!
    let diff_out = Command::new(cli_bin())
        .args([
            "diff",
            before_json.to_str().unwrap(),
            after_json.to_str().unwrap(),
            "--fail-on-regression",
        ])
        .output()
        .expect("run heapguard diff");
    assert!(
        !diff_out.status.success(),
        "diff --fail-on-regression should exit non-zero on regression!"
    );
    let diff_stdout = String::from_utf8_lossy(&diff_out.stdout);
    assert!(
        diff_stdout.contains("Regressions (2):")
            && diff_stdout.contains("feat_demo::hot_target")
            && diff_stdout.contains("feat_demo::pure_via_doc_alias"),
        "expected both regressions in diff output, got:\n{diff_stdout}"
    );

    // 4. Reverse diff (`after` -> `before`) has 0 regressions and exits 0!
    let improve_out = Command::new(cli_bin())
        .args([
            "diff",
            after_json.to_str().unwrap(),
            before_json.to_str().unwrap(),
            "--fail-on-regression",
        ])
        .output()
        .expect("run reverse heapguard diff");
    assert!(
        improve_out.status.success(),
        "reverse diff should have 0 regressions and succeed!\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&improve_out.stdout),
        String::from_utf8_lossy(&improve_out.stderr)
    );

    // 5. Verify `--assume-alloc-free` clears `extern "C"` FFI unknowns cleanly!
    fs::write(
        root.join("src/lib.rs"),
        r#"unsafe extern "C" {
    fn fast_c_hash(x: u64) -> u64;
}

pub fn call_ffi(x: u64) -> u64 {
    unsafe { fast_c_hash(x) }
}
"#,
    )
    .unwrap();
    fs::write(root.join("heapguard.toml"), "mode = \"fast\"\n").unwrap();

    let ffi_fail = Command::new(cli_bin())
        .args([
            "check",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--format",
            "json",
            "--assert-alloc-free",
            "call_ffi",
        ])
        .output()
        .expect("run FFI check without assume-alloc-free");
    assert!(
        !ffi_fail.status.success(),
        "extern C call must fail --assert-alloc-free without --assume-alloc-free"
    );

    let ffi_pass = Command::new(cli_bin())
        .args([
            "check",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--format",
            "json",
            "--assume-alloc-free",
            "fast_c_hash",
            "--assert-alloc-free",
            "call_ffi",
        ])
        .output()
        .expect("run FFI check with --assume-alloc-free");
    assert!(
        ffi_pass.status.success(),
        "--assume-alloc-free fast_c_hash should prove call_ffi allocation-free!\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&ffi_pass.stdout),
        String::from_utf8_lossy(&ffi_pass.stderr)
    );
}

/// kyle-elliott/heapguard#21: a witness that enters another workspace crate through its summary names
/// the callee once, at the call that it makes, and keeps the locations of the frames below it.
/// kyle-elliott/heapguard#22: a polymorphic body whose only unknowns are its type parameters has its
/// own status, and `--assert-alloc-free` and its in-source marker check it through the instances
/// of other crates.
#[test]
fn cli_cross_crate_witness_locations_and_generic_instances() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for (name, deps, body) in [
        (
            "a",
            "",
            r"pub fn alloc_vec(n: usize) -> Vec<u8> {
    let mut v = Vec::new();
    v.push(n as u8);
    v
}

pub trait Store { fn put(&self, v: u64) -> u64; }

pub struct Mem;
impl Store for Mem { fn put(&self, v: u64) -> u64 { v + 1 } }

pub struct Heap;
impl Store for Heap { fn put(&self, v: u64) -> u64 { *Box::new(v) } }

/// @heapguard:alloc_free
pub fn total<S: Store>(s: &S) -> u64 { s.put(2) }
",
        ),
        (
            "b",
            "\n[dependencies]\na = { path = \"../a\" }\n",
            r"pub fn wit() -> usize {
    a::alloc_vec(3).len()
}

pub fn mono() -> u64 { a::total(&a::Mem) }

pub fn dynamic(s: &dyn a::Store) -> u64 { s.put(1) }
",
        ),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{deps}"
            ),
        )
        .unwrap();
        fs::write(root.join(name).join("src/lib.rs"), body).unwrap();
    }
    let report_path = root.join("report.json");
    let check = || {
        let out = Command::new(cli_bin())
            .args(["check", "--mode", "deep", "--workspace", "--manifest-path"])
            .arg(root.join("Cargo.toml"))
            .args(["--format", "json", "-o"])
            .arg(&report_path)
            .args(["--assert-alloc-free", "total"])
            .output()
            .expect("run cargo-heapguard check");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };

    // `total::<S>` is unknown through `S::put`, and its only instance, `total::<Mem>` in `b`,
    // allocates nothing.
    let (ok, stderr) = check();
    assert!(ok, "the instance of `total` is allocation-free:\n{stderr}");
    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    let entry = |krate: &str, list: &str, name: &str| {
        report["crates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["crate_name"] == krate)
            .flat_map(|c| c[list].as_array().cloned().unwrap_or_default())
            .find(|f| f["display_name"] == name)
            .unwrap_or_else(|| panic!("no `{name}` in the {list} of `{krate}`: {report}"))
    };
    assert_eq!(
        entry("a", "functions", "total::<S>")["incomplete_reason"],
        "type_parameter"
    );
    assert_eq!(
        entry("b", "functions", "dynamic")["incomplete_reason"],
        "unresolved"
    );
    let instance = entry("b", "instances", "a::total::<a::Mem>");
    assert_eq!(instance["allocation_free"], true, "{instance}");
    assert_eq!(instance["generic_def"], "a::total", "{instance}");

    let wit = entry("b", "functions", "wit");
    assert_eq!(
        wit["primary_witness"],
        serde_json::json!([
            "wit",
            "a::alloc_vec",
            "std::vec::Vec::<u8>::push",
            "RawVec::grow_one",
            "allocator::allocate"
        ]),
        "the frame of `alloc_vec` appears once: {wit}"
    );
    let location = |idx: usize| wit["primary_witness_locations"][idx].as_str().unwrap_or("");
    assert!(
        location(0).starts_with('b') && location(0).ends_with("lib.rs:2:5"),
        "`wit` calls `alloc_vec` on line 2: {wit}"
    );
    assert!(
        location(1).starts_with('a') && location(1).ends_with("lib.rs:3:5"),
        "`alloc_vec` calls `push` on line 3, not at its definition: {wit}"
    );
    assert!(
        location(2).contains("vec"),
        "the frame of `push` keeps its location from the cache: {wit}"
    );

    // An instance that allocates fails the assertion of `total`.
    let b_lib = root.join("b/src/lib.rs");
    let mut source = fs::read_to_string(&b_lib).unwrap();
    source.push_str("\npub fn heap() -> u64 { a::total(&a::Heap) }\n");
    fs::write(&b_lib, source).unwrap();
    let (ok, stderr) = check();
    assert!(!ok, "`total::<Heap>` allocates:\n{stderr}");
    assert!(
        stderr.contains("FAILED allocation-free assertion for `a::total::<S>`")
            && stderr.contains("FAILED in-source alloc_free assertion for `a::total::<S>`")
            && stderr.contains("trait method of a type parameter")
            && stderr.contains("a::total::<a::Heap> (analyzed in b)"),
        "expected the allocating instance in the failure, got:\n{stderr}"
    );
    assert!(
        !stderr.contains("a::total::<a::Mem>"),
        "the instance that allocates nothing passes:\n{stderr}"
    );
}

/// kyle-elliott/heapguard#37: `--mode cached` builds with the features that `cargo check` unifies
/// across the workspace: `a` compiles only with the feature `x` of `fdep` that `b` enables, and
/// resolves its call into `fdep` through the summary of that build.
#[test]
fn cli_cached_mode_unifies_the_features_of_the_workspace() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let workspace = "[workspace]\nmembers = [\"fdep\", \"a\", \"b\"]\nresolver = \"3\"\n";
    fs::write(root.join("Cargo.toml"), workspace).unwrap();
    for (name, tail, body) in [
        (
            "fdep",
            "[features]\nx = []",
            "#[cfg(feature = \"x\")]\npub fn only_x() -> Box<u32> { Box::new(1) }",
        ),
        (
            "a",
            "[dependencies]\nfdep = { path = \"../fdep\" }",
            "pub fn uses_x() -> Box<u32> { fdep::only_x() }",
        ),
        (
            "b",
            "[dependencies]\nfdep = { path = \"../fdep\", features = [\"x\"] }",
            "pub fn b() -> Box<u32> { fdep::only_x() }",
        ),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        let package = format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{tail}\n"
        );
        fs::write(root.join(name).join("Cargo.toml"), package).unwrap();
        fs::write(root.join(name).join("src/lib.rs"), body).unwrap();
    }
    let report_path = root.join("report.json");
    let out = Command::new(cli_bin())
        .args(["check", "--mode", "cached", "--workspace", "--format"])
        .args(["json", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .arg("-o")
        .arg(&report_path)
        .output()
        .expect("run cargo-heapguard check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "`a` builds with the feature that `b` enables:\n{stderr}"
    );

    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    let crates = report["crates"].as_array().unwrap();
    let names: Vec<&str> = crates
        .iter()
        .map(|c| c["crate_name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["a", "b", "fdep"]);
    let uses_x = crates[0]["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["display_name"] == "uses_x")
        .unwrap_or_else(|| panic!("no `uses_x` in the report of `a`: {report}"));
    assert!(
        uses_x["effects"]["incomplete"] == false && uses_x["primary_witness"][1] == "fdep::only_x",
        "`uses_x` allocates through the summary of `fdep` with `x`: {uses_x}"
    );
}

/// kyle-elliott/heapguard#58: the calls of `std` functions without MIR resolve to complete
/// models: splitting `PATH`, spawning a thread and `set_var` on its hot path (its panic message
/// formats an `io::Error`) allocate, cloning a descriptor does not. A `no_std` crate reaches `std`
/// only through a dependency, so the compiler prints the `std` items of the dependency's MIR by
/// the modules that define them (`std::io::stdio::_eprint`, `std::sync::poison::condvar::Condvar`):
/// the models still apply to their paths in `std` (kyle-elliott/heapguard#67), so the `eprintln!`
/// of the dependency allocates and its `Condvar::notify_one` does not.
#[test]
fn cli_std_calls_without_mir_resolve_to_complete_models() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    for dir in ["bare/src", "stdcalls/src", "warnlib/src"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"bare\", \"stdcalls\"]\nexclude = [\"warnlib\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for name in ["stdcalls", "warnlib"] {
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
        )
        .unwrap();
    }
    fs::write(
        root.join("bare/Cargo.toml"),
        "[package]\nname = \"bare\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
         [dependencies]\nwarnlib = { path = \"../warnlib\" }\n",
    )
    .unwrap();
    fs::write(
        root.join("warnlib/src/lib.rs"),
        r#"pub fn warn(x: u32) {
    eprintln!("warn {x}");
}

pub struct Waker(std::sync::Condvar);

impl Waker {
    pub fn wake(&self) {
        self.0.notify_one();
    }
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("bare/src/lib.rs"),
        r"#![no_std]

pub fn warn_once(x: u32) {
    warnlib::warn(x);
}

pub fn wake_once(waker: &warnlib::Waker) {
    waker.wake();
}
",
    )
    .unwrap();
    fs::write(
        root.join("stdcalls/src/lib.rs"),
        r"#[cfg(unix)]
pub fn clone_fd(file: &std::fs::File) -> std::io::Result<std::os::fd::OwnedFd> {
    std::os::fd::AsFd::as_fd(file).try_clone_to_owned()
}

pub fn count_paths(value: &std::ffi::OsStr) -> usize {
    std::env::split_paths(value).count()
}

pub fn set(key: &str, value: &str) {
    unsafe { std::env::set_var(key, value) }
}

pub fn spawn_and_join() {
    let _ = std::thread::spawn(|| ()).join();
}
",
    )
    .unwrap();
    let report_path = root.join("report.json");
    let out = Command::new(cli_bin())
        .args(["check", "--mode", "deep", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .args(["--format", "json", "-o"])
        .arg(&report_path)
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "`check` runs:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    let functions: Vec<&serde_json::Value> = report["crates"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|krate| krate["functions"].as_array().unwrap())
        .collect();
    // The effects of `set` on its hot path, the effects of the others on every path; the report
    // gives `hot_effects` where they differ from `effects`. The thread and descriptor functions of
    // `std` are checked on Linux, where their models are reviewed.
    let linux = cfg!(target_os = "linux");
    for (name, effects, allocates, checked) in [
        ("warn_once", "effects", true, true),
        ("wake_once", "effects", false, true),
        ("count_paths", "effects", true, true),
        ("set", "hot_effects", true, true),
        ("spawn_and_join", "effects", true, linux),
        ("clone_fd", "effects", false, linux),
    ] {
        if !checked {
            continue;
        }
        let function = functions
            .iter()
            .find(|f| f["display_name"] == name)
            .unwrap_or_else(|| panic!("no `{name}` in the report: {report}"));
        let effects = function.get(effects).unwrap_or(&function["effects"]);
        let may = effects["may"].as_str().unwrap_or_default();
        assert!(
            effects["incomplete"] == false
                && if allocates {
                    may.contains("ALLOCATE")
                } else {
                    may.is_empty()
                },
            "`{name}` is complete and {}: {function}",
            if allocates {
                "allocates"
            } else {
                "allocation-free"
            }
        );
    }
}

/// kyle-elliott/heapguard#55: a witness names each call once, also across crates. `b` walks its
/// own instance of the recursive `a::walk` (it knows the closure), whose recursive call reaches
/// `walk` through the summary of `a`, and that summary's witness starts at the same call. The
/// witness of `b` then starts there instead of showing the call twice, and `call_edges` counts the
/// calls of the frames.
#[test]
fn cli_cross_crate_witness_names_a_recursive_call_once() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for (name, deps, body) in [
        (
            "a",
            "",
            r#"pub struct Node {
    pub value: u32,
    pub bad: bool,
    pub children: Vec<Node>,
}

pub fn walk(node: &Node, visit: &dyn Fn(u32)) -> Result<(), String> {
    visit(node.value);
    if node.bad {
        return Err(format!("bad {}", node.value));
    }
    for child in &node.children {
        walk(child, visit)?;
    }
    Ok(())
}
"#,
        ),
        (
            "b",
            "\n[dependencies]\na = { path = \"../a\" }\n",
            "pub fn call_walk(node: &a::Node) -> Result<(), String> {\n    a::walk(node, &|_| {})\n}\n",
        ),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{deps}"
            ),
        )
        .unwrap();
        fs::write(root.join(name).join("src/lib.rs"), body).unwrap();
    }
    let report_path = root.join("report.json");
    let out = Command::new(cli_bin())
        .args(["check", "--mode", "deep", "--workspace", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .args(["--format", "json", "-o"])
        .arg(&report_path)
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "`check` runs:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    let diagnostic = report["crates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|krate| krate["crate_name"] == "b")
        .flat_map(|krate| krate["diagnostics"].as_array().unwrap())
        .find(|diagnostic| diagnostic["function"] == "call_walk")
        .unwrap_or_else(|| panic!("no diagnostic of `call_walk`: {report}"));
    // `call_walk` calls `walk` (line 2), which calls itself (line 13), which calls `visit`
    // (line 8): three calls.
    assert_eq!(
        diagnostic["witness"],
        serde_json::json!([
            "call_walk",
            "a::walk",
            "walk",
            "std::ops::Fn::call (unresolved dynamic dispatch)"
        ]),
        "{diagnostic}"
    );
    let locations: Vec<&str> = diagnostic["witness_locations"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        matches!(
            locations.as_slice(),
            [call, recursion, visit]
                if call.ends_with("lib.rs:2:5")
                    && recursion.ends_with("lib.rs:13:9")
                    && visit.ends_with("lib.rs:8:5")
        ),
        "{diagnostic}"
    );
    assert_eq!(diagnostic["call_edges"], 3, "{diagnostic}");
}

/// Writes the library crate `name` at `version` to `dir`, with the manifest lines `tail` after its
/// package and the source `lib`.
fn write_lib(dir: &Path, name: &str, version: &str, tail: &str, lib: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2024\"\n{tail}\n"
        ),
    )
    .unwrap();
    fs::write(dir.join("src/lib.rs"), lib).unwrap();
}

/// The functions of the crate `app` in the JSON report of `check --mode <mode>` of the workspace
/// of `manifest`: their names, sorted, and whether each is allocation-free; and the report.
fn app_allocation_free(manifest: &Path, mode: &str) -> (Vec<(String, bool)>, serde_json::Value) {
    let out = Command::new(cli_bin())
        .args(["check", "--mode", mode, "--workspace", "--format", "json"])
        .arg("--manifest-path")
        .arg(manifest)
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "`check` runs:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON report");
    let mut functions: Vec<(String, bool)> = report["crates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|krate| krate["crate_name"] == "app")
        .flat_map(|krate| krate["functions"].as_array().unwrap())
        .map(|f| {
            (
                f["display_name"].as_str().unwrap().to_owned(),
                f["allocation_free"] == true,
            )
        })
        .collect();
    functions.sort();
    (functions, report)
}

/// kyle-elliott/heapguard#66: two versions of `foo` outside the workspace, each reached through a
/// wrapper, print their `make` alike, and each keeps its own effects in either order of the
/// callers: `make` of version 1 allocates, that of version 2 does not. The witness names `make` by
/// its path.
#[test]
fn cli_two_versions_of_a_crate_keep_their_own_effects() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    for (dir, version, lib) in [
        (
            "foo1",
            "1.0.0",
            "pub fn make() -> usize {\n    vec![1u8, 2, 3].len()\n}\n",
        ),
        ("foo2", "2.0.0", "pub fn make() -> usize {\n    3\n}\n"),
    ] {
        write_lib(&root.join(dir), "foo", version, "", lib);
    }
    for (wrapper, foo) in [("w1", "foo1"), ("w2", "foo2")] {
        write_lib(
            &root.join(wrapper),
            wrapper,
            "0.1.0",
            &format!("[dependencies]\nfoo = {{ path = \"../{foo}\" }}"),
            "pub fn call() -> usize {\n    foo::make()\n}\n",
        );
    }
    let app = "[dependencies]\nw1 = { path = \"../w1\" }\nw2 = { path = \"../w2\" }\n\n[workspace]";
    write_lib(&root.join("app"), "app", "0.1.0", app, "");
    let through = |v: u8| format!("pub fn through_v{v}() -> usize {{\n    w{v}::call()\n}}\n");
    for order in [[1, 2], [2, 1]] {
        let source: String = order.into_iter().map(through).collect();
        fs::write(root.join("app/src/lib.rs"), source).unwrap();
        let (functions, report) = app_allocation_free(&root.join("app/Cargo.toml"), "deep");
        assert_eq!(
            functions,
            [
                ("through_v1".to_owned(), false),
                ("through_v2".to_owned(), true)
            ],
            "`through_v1` allocates and `through_v2` does not, `through_v{}` first: {report}",
            order[0]
        );
        let witness: Vec<&str> = report["crates"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|krate| krate["functions"].as_array().unwrap())
            .filter(|f| f["display_name"] == "through_v1")
            .flat_map(|f| f["primary_witness"].as_array().into_iter().flatten())
            .take(3)
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert_eq!(
            witness,
            ["through_v1", "w1::call", "foo::make"],
            "`through_v{}` first: {report}",
            order[0]
        );
    }
}

/// kyle-elliott/heapguard#66: the summary of the workspace member `foo` stands for its own `make`,
/// not for the `make` of another version of `foo` outside the workspace, which allocates.
#[test]
fn cli_summary_cache_stands_only_for_its_own_crate() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ws = tmp.path().join("ws");
    let ext = tmp.path().join("ext");
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        ws.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"foo\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    write_lib(
        &ext.join("foo1"),
        "foo",
        "1.0.0",
        "",
        "pub fn make() -> usize {\n    vec![1u8, 2, 3].len()\n}\n",
    );
    write_lib(
        &ext.join("w1"),
        "w1",
        "0.1.0",
        "[dependencies]\nfoo = { path = \"../foo1\" }",
        "pub fn call() -> usize {\n    foo::make()\n}\n",
    );
    write_lib(
        &ws.join("foo"),
        "foo",
        "2.0.0",
        "",
        "pub fn make() -> usize {\n    3\n}\n",
    );
    write_lib(
        &ws.join("app"),
        "app",
        "0.1.0",
        "[dependencies]\nfoo = { path = \"../foo\" }\nw1 = { path = \"../../ext/w1\" }",
        "pub fn through_v1() -> usize {\n    w1::call()\n}\n\n\
         pub fn through_v2() -> usize {\n    foo::make()\n}\n",
    );
    let (functions, report) = app_allocation_free(&ws.join("Cargo.toml"), "deep");
    assert_eq!(
        functions,
        [
            ("through_v1".to_owned(), false),
            ("through_v2".to_owned(), true)
        ],
        "`through_v1` allocates through `make` of `foo` 1: {report}"
    );
}
