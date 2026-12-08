use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;

/// `cargo-heapguard` of this build. It runs the lint library and the Dylint driver beside it, which
/// `cargo test` does not build (a `cdylib` and another package's binary): build them here, so the
/// tests never run a stale lint.
fn cli_bin() -> PathBuf {
    static BUILT: Once = Once::new();
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_cargo-heapguard"));
    BUILT.call_once(|| {
        // `<target>/<profile>/cargo-heapguard`
        let target = bin.ancestors().nth(2).expect("target directory");
        let profile = bin.parent().and_then(Path::file_name).expect("profile directory");
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let mut cmd = Command::new(cargo);
        cmd.args(["build", "-p", "heapguard_lint", "-p", "heapguard-driver", "--target-dir"])
            .arg(target)
            .current_dir(&workspace);
        if profile == "release" {
            cmd.arg("--release");
        }
        let status = cmd.status().expect("run `cargo build` of the lint and the driver");
        assert!(status.success(), "`cargo build -p heapguard_lint -p heapguard-driver` failed");
    });
    bin
}

fn create_fixture_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create tempdir");
    let root = dir.path();

    fs::write(
        root.join("Cargo.toml"),
        r#"[workspace]
members = ["dep_lib", "app_bin"]
resolver = "2"
"#,
    )
    .unwrap();

    fs::create_dir_all(root.join("dep_lib/src")).unwrap();
    fs::write(
        root.join("dep_lib/Cargo.toml"),
        r#"[package]
name = "dep_lib"
version = "0.1.0"
edition = "2024"
"#,
    )
    .unwrap();
    fs::write(
        root.join("dep_lib/src/lib.rs"),
        r#"pub fn pure_add(a: u64, b: u64) -> u64 {
    a.wrapping_add(b)
}

pub fn must_box(x: u64) -> Box<u64> {
    Box::new(x)
}

pub fn maybe_box(flag: bool, x: u64) -> Option<Box<u64>> {
    if flag {
        Some(Box::new(x))
    } else {
        None
    }
}

pub fn my_custom_arena_alloc(size: usize) -> usize {
    size
}
"#,
    )
    .unwrap();

    fs::create_dir_all(root.join("app_bin/src")).unwrap();
    fs::write(
        root.join("app_bin/Cargo.toml"),
        r#"[package]
name = "app_bin"
version = "0.1.0"
edition = "2024"

[dependencies]
dep_lib = { path = "../dep_lib" }
"#,
    )
    .unwrap();
    fs::write(
        root.join("app_bin/src/main.rs"),
        r#"pub fn calls_free_dep(x: u64) -> u64 {
    dep_lib::pure_add(x, 1)
}

pub fn calls_alloc_dep(x: u64) -> Box<u64> {
    dep_lib::must_box(x)
}

pub fn calls_custom_alloc() -> usize {
    dep_lib::my_custom_arena_alloc(64)
}

fn main() {
    let _ = calls_free_dep(10);
    let _ = calls_alloc_dep(20);
    let _ = calls_custom_alloc();
}
"#,
    )
    .unwrap();

    dir
}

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
        results
            .iter()
            .any(|r| r["message"]["text"]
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

    // 4. `hotspots` and `--mode deep` smoke test
    let hotspots = Command::new(cli_bin())
        .args([
            "hotspots",
            "--mode",
            "deep",
            "--manifest-path",
            manifest.to_str().unwrap(),
        ])
        .output()
        .expect("run hotspots --mode deep");
    assert!(
        hotspots.status.success(),
        "hotspots --mode deep failed:\n{}",
        String::from_utf8_lossy(&hotspots.stderr)
    );
    let hs_stdout = String::from_utf8_lossy(&hotspots.stdout);
    assert!(hs_stdout.contains("HeapGuard Top Allocation Hotspots"));
}

#[test]
fn cli_closed_world_cha_and_open_trait() {
    let ws = tempfile::tempdir().expect("tempdir");
    let root = ws.path();

    fs::write(
        root.join("Cargo.toml"),
        r#"[workspace]
members = ["trait_lib", "impl_bin"]
resolver = "2"
"#,
    )
    .unwrap();

    fs::create_dir_all(root.join("trait_lib/src")).unwrap();
    fs::write(
        root.join("trait_lib/Cargo.toml"),
        r#"[package]
name = "trait_lib"
version = "0.1.0"
edition = "2021"
"#,
    )
    .unwrap();
    fs::write(
        root.join("trait_lib/src/lib.rs"),
        r#"pub trait PureCodec {
    fn encode(&self, x: u64) -> u64;
}

pub trait AllocCodec {
    fn encode_box(&self, x: u64) -> Box<u64>;
}

pub fn run_pure_codec(c: &dyn PureCodec, x: u64) -> u64 {
    c.encode(x)
}

pub fn run_alloc_codec(c: &dyn AllocCodec, x: u64) -> Box<u64> {
    c.encode_box(x)
}
"#,
    )
    .unwrap();

    fs::create_dir_all(root.join("impl_bin/src")).unwrap();
    fs::write(
        root.join("impl_bin/Cargo.toml"),
        r#"[package]
name = "impl_bin"
version = "0.1.0"
edition = "2021"

[dependencies]
trait_lib = { path = "../trait_lib" }
"#,
    )
    .unwrap();
    fs::write(
        root.join("impl_bin/src/main.rs"),
        r#"use trait_lib::{AllocCodec, PureCodec};

struct FastCodec;
impl PureCodec for FastCodec {
    fn encode(&self, x: u64) -> u64 {
        x.wrapping_add(7)
    }
}

struct BoxCodec;
impl AllocCodec for BoxCodec {
    fn encode_box(&self, x: u64) -> Box<u64> {
        Box::new(x)
    }
}

fn main() {
    let f = FastCodec;
    let b = BoxCodec;
    let _ = trait_lib::run_pure_codec(&f, 1);
    let _ = trait_lib::run_alloc_codec(&b, 2);
}
"#,
    )
    .unwrap();

    let manifest = root.join("Cargo.toml");

    // 1. Without `--closed-world`: `trait_lib::run_pure_codec` is open-world -> must FAIL --assert-alloc-free!
    let open_out = Command::new(cli_bin())
        .args([
            "check",
            "--mode",
            "cached",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--format",
            "json",
            "--assert-alloc-free",
            "run_pure_codec",
        ])
        .output()
        .expect("run open-world check");
    assert!(
        !open_out.status.success(),
        "without --closed-world, pub trait PureCodec must remain unknown"
    );

    // 2. With `--closed-world`:
    //    - `trait_lib::run_pure_codec` resolves across crates to `impl_bin::FastCodec` -> proven allocation-free!
    //    - `trait_lib::run_alloc_codec` resolves to `impl_bin::BoxCodec` -> catches transitive allocation!
    let cw_json_path = root.join("cw.json");
    let cw_out = Command::new(cli_bin())
        .args([
            "check",
            "--mode",
            "cached",
            "--closed-world",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--format",
            "json",
            "-o",
            cw_json_path.to_str().unwrap(),
            "--assert-alloc-free",
            "run_pure_codec",
        ])
        .output()
        .expect("run closed-world check");
    assert!(
        cw_out.status.success(),
        "--closed-world should prove run_pure_codec allocation-free!\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&cw_out.stdout),
        String::from_utf8_lossy(&cw_out.stderr)
    );

    let cw_raw = fs::read_to_string(&cw_json_path).expect("read cw.json");
    let cw_rep: serde_json::Value = serde_json::from_str(&cw_raw).expect("parse cw.json");
    let trait_lib = cw_rep["crates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["crate_name"] == "trait_lib")
        .expect("trait_lib report");
    let alloc_fn = trait_lib["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["display_name"] == "run_alloc_codec")
        .expect("run_alloc_codec summary");
    assert_eq!(
        alloc_fn["effects"]["incomplete"], false,
        "run_alloc_codec should be complete under --closed-world: {alloc_fn}"
    );
    assert!(
        alloc_fn["effects"]["may"]
            .as_str()
            .unwrap_or("")
            .contains("ALLOCATE"),
        "run_alloc_codec should catch downstream Box::new allocation: {alloc_fn}"
    );

    // 3. With `--closed-world --open-trait trait_lib::PureCodec`:
    //    `run_pure_codec` must stay open (fail --assert-alloc-free)!
    let open_trait_out = Command::new(cli_bin())
        .args([
            "check",
            "--mode",
            "cached",
            "--closed-world",
            "--open-trait",
            "trait_lib::PureCodec",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--format",
            "json",
            "--assert-alloc-free",
            "run_pure_codec",
        ])
        .output()
        .expect("run --open-trait check");
    assert!(
        !open_trait_out.status.success(),
        "--open-trait trait_lib::PureCodec must keep run_pure_codec unresolved"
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

/// napbat/heapguard#3: `--assert-alloc-free` must not pass a generic function whose trait-method
/// call through a type parameter may allocate; its allocating instance must show the impl.
#[test]
fn cli_generic_trait_parameter_call_is_not_allocation_free() {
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
        r#"pub trait Source { fn size(&self) -> usize; }

/// Any implementation may allocate, so this is not provably allocation-free.
pub fn generic_size<S: Source>(source: &S) -> usize { source.size() }

pub struct Heap;
impl Source for Heap { fn size(&self) -> usize { vec![1u8, 2, 3].len() } }

pub struct Stack;
impl Source for Stack { fn size(&self) -> usize { 3 } }

pub fn heap_size() -> usize { generic_size(&Heap) }

pub fn stack_size() -> usize { generic_size(&Stack) }
"#,
    )
    .unwrap();
    let manifest = root.join("Cargo.toml");
    let check = |query: &str| {
        Command::new(cli_bin())
            .args(["check", "--mode", "deep", "--manifest-path"])
            .arg(&manifest)
            .args(["--format", "json", "--assert-alloc-free", query])
            .output()
            .expect("run cargo-heapguard check")
    };

    let generic = check("generic_size");
    assert!(
        !generic.status.success(),
        "generic_size calls `S::size`, which may allocate: it must fail --assert-alloc-free"
    );
    let generic_stderr = String::from_utf8_lossy(&generic.stderr);
    assert!(
        generic_stderr.contains("trait method of a type parameter"),
        "expected the unresolved type-parameter call in the witness, got:\n{generic_stderr}"
    );

    let heap = check("heap_size");
    assert!(!heap.status.success(), "heap_size reaches `<Heap as Source>::size`, which allocates");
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
}

/// napbat/heapguard#4: a workspace member analyzed only as a dependency stays in the report of
/// every run, and a quiet (`--format json`) run prints no warnings that cargo replays from an
/// earlier run (here those of `ext`, a path dependency outside the workspace, which stays fresh).
#[test]
fn cli_warm_runs_keep_dependency_members_and_stay_quiet() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\nexclude = [\"ext\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for (name, dep, body) in [
        ("ext", "", "pub fn ext(x: u64) -> u64 { let unused = x; 1 }\n"),
        ("a", "ext", "pub fn boxed(x: u64) -> Box<u64> { Box::new(ext::ext(x)) }\n"),
        ("b", "a", "pub fn via_b(x: u64) -> Box<u64> { a::boxed(x) }\n"),
        ("c", "a", "pub fn via_c(x: u64) -> Box<u64> { a::boxed(x) }\n"),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        let deps = if dep.is_empty() {
            String::new()
        } else {
            format!("\n[dependencies]\n{dep} = {{ path = \"../{dep}\" }}\n")
        };
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{deps}"),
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

/// napbat/heapguard#5: `--ignore-cold` gates leave out error-path allocations,
/// `--assert-alloc-free` names whole paths (`--assert-alloc-free-prefix` a module), and witness
/// frames carry their source locations.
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
        (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
    };

    // The only allocation of `parse_pair` is the `format!` of the error of `parse_digit`.
    let (ok, stderr) = check(&["--assert-alloc-free", "digits::parse_pair"]);
    assert!(!ok, "parse_pair allocates on its error path:\n{stderr}");
    let (ok, stderr) = check(&["--ignore-cold", "--assert-alloc-free", "digits::parse_pair"]);
    assert!(ok, "--ignore-cold leaves out the error path of parse_pair:\n{stderr}");
    // The crate name and the whole module both name it.
    let (ok, stderr) = check(&[
        "--ignore-cold",
        "--assert-alloc-free",
        "cold_repro::digits::parse_pair",
        "--assert-alloc-free-prefix",
        "digits",
    ]);
    assert!(ok, "both functions of `digits` allocate only on cold paths:\n{stderr}");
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
            .find(|f| f["display_name"] == name)
            .unwrap_or_else(|| panic!("no `{name}` in {krate}"))
            .clone()
    };
    let pair = function("digits::parse_pair");
    assert_eq!(pair["allocation_free"], false);
    assert_eq!(pair["hot_allocation_free"], true);
    assert_eq!(function("parse_pair_boxed")["hot_allocation_free"], false);
    let locations = pair["primary_witness_locations"].as_array().unwrap();
    assert!(
        locations[1].as_str().is_some_and(|l| l.starts_with("src") && l.contains("lib.rs:3:")),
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
