//! Whole-workspace runs: the modes, the closed world, features, configuration files and diffs.

use super::{cli_bin, create_fixture_workspace};
use std::fs;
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

/// The library of `trait_lib` is named `codec_traits`: its summary cache and report carry the
/// crate name, which closed-world Pass 2 must map back to the package to check it again.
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

[lib]
name = "codec_traits"
"#,
    )
    .unwrap();
    fs::write(
        root.join("trait_lib/src/lib.rs"),
        r"pub trait PureCodec {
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
",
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
        r"use codec_traits::{AllocCodec, PureCodec};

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
    let _ = codec_traits::run_pure_codec(&f, 1);
    let _ = codec_traits::run_alloc_codec(&b, 2);
}
",
    )
    .unwrap();

    let manifest = root.join("Cargo.toml");

    // 1. Without `--closed-world`: `codec_traits::run_pure_codec` is open-world -> must FAIL --assert-alloc-free!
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
    //    - `codec_traits::run_pure_codec` resolves across crates to `impl_bin::FastCodec` -> proven allocation-free!
    //    - `codec_traits::run_alloc_codec` resolves to `impl_bin::BoxCodec` -> catches transitive allocation!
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
        .find(|c| c["crate_name"] == "codec_traits")
        .expect("codec_traits report");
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

    // 3. With `--closed-world --open-trait codec_traits::PureCodec`:
    //    `run_pure_codec` must stay open (fail --assert-alloc-free)!
    let open_trait_out = Command::new(cli_bin())
        .args([
            "check",
            "--mode",
            "cached",
            "--closed-world",
            "--open-trait",
            "codec_traits::PureCodec",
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
        "--open-trait codec_traits::PureCodec must keep run_pure_codec unresolved"
    );
}

/// `--closed-world` closes only the traits of workspace members: `ext` is a path dependency outside
/// the workspace, and its own impl of `Sink` allocates. The impls of the crate under analysis join
/// its call graph, so a cycle through a workspace trait closes from below, also through a generic
/// impl and a forwarding impl for `&T`, whose overrides run their own bodies. kyle-elliott/heapguard#28:
/// the index holds the default methods that the impls of another crate inherit, also those of a
/// generic impl and those with type parameters of their own.
#[test]
fn cli_closed_world_external_traits_and_impl_cycles() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let write = |path: &str, contents: &str| {
        let path = tmp.path().join(path);
        fs::create_dir_all(path.parent().expect("parent directory")).unwrap();
        fs::write(path, contents).unwrap();
    };
    let package = |name: &str, deps: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [dependencies]\n{deps}"
        )
    };
    write("ext/Cargo.toml", &package("ext", ""));
    write(
        "ext/src/lib.rs",
        r"pub trait Sink {
    fn put(&self, v: u64) -> usize;
}

pub struct Alloc;
impl Sink for Alloc {
    fn put(&self, v: u64) -> usize {
        Box::new(v).count_ones() as usize
    }
}
",
    );
    write(
        "ws/Cargo.toml",
        "[workspace]\nmembers = [\"cw_a\", \"cw_b\"]\nresolver = \"2\"\n",
    );
    write(
        "ws/cw_a/Cargo.toml",
        &package("cw_a", "ext = { path = \"../../ext\" }\n"),
    );
    write(
        "ws/cw_a/src/lib.rs",
        r"use std::sync::Arc;

pub struct Quiet;
impl ext::Sink for Quiet {
    fn put(&self, _v: u64) -> usize {
        0
    }
}

pub trait Src {
    fn len(&self) -> usize;
}

pub struct Leaf;
impl Src for Leaf {
    fn len(&self) -> usize {
        1
    }
}

pub struct Shared(pub Arc<dyn Src>);
impl Src for Shared {
    fn len(&self) -> usize {
        self.0.len()
    }
}

pub struct Enc<R>(pub R);
impl<R: Src> Src for Enc<R> {
    fn len(&self) -> usize {
        self.0.len()
    }
}

impl<T: Src + ?Sized> Src for &T { fn len(&self) -> usize { (**self).len() } }

pub fn total(s: &Shared) -> usize {
    s.len()
}

pub trait Fmt {
    fn width(&self) -> usize;
    fn padded(&self) -> usize {
        self.width() + 1
    }
}

pub trait Map {
    fn base(&self) -> usize;
    fn scaled<T>(&self) -> usize {
        self.base() * core::mem::size_of::<T>()
    }
}

pub struct Plain;
impl Fmt for Plain {
    fn width(&self) -> usize {
        1
    }
}
impl Map for Plain {
    fn base(&self) -> usize {
        1
    }
    fn scaled<T>(&self) -> usize {
        core::mem::size_of::<T>()
    }
}

pub fn total_padded(f: &dyn Fmt) -> usize {
    f.padded()
}

pub fn total_scaled<M: Map>(m: &M) -> usize {
    m.scaled::<u64>()
}

pub trait Probe { fn probe(&self) -> usize; }
impl Probe for Plain { fn probe(&self) -> usize { 0 } }

impl<T: Probe + ?Sized> Probe for &T {
    fn probe(&self) -> usize {
        vec![0u8; 2].len() + (**self).probe()
    }
}

pub fn total_probe(p: &dyn Probe) -> usize {
    p.probe()
}
",
    );
    write(
        "ws/cw_b/Cargo.toml",
        &package(
            "cw_b",
            "ext = { path = \"../../ext\" }\ncw_a = { path = \"../cw_a\" }\n",
        ),
    );
    write(
        "ws/cw_b/src/lib.rs",
        r"pub fn send(s: &dyn ext::Sink) -> usize {
    s.put(1)
}

pub struct Boxed<R>(pub R);
impl<R: cw_a::Fmt> cw_a::Fmt for Boxed<R> {
    fn width(&self) -> usize {
        vec![0u8; 4].len() + self.0.width()
    }
}

pub struct Wide;
impl cw_a::Map for Wide {
    fn base(&self) -> usize {
        vec![0u8; 8].len()
    }
}
",
    );

    let manifest = tmp.path().join("ws/Cargo.toml");
    let json_path = tmp.path().join("cw.json");
    let out = Command::new(cli_bin())
        .args([
            "check",
            "--mode",
            "deep",
            "--closed-world",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--format",
            "json",
            "-o",
            json_path.to_str().unwrap(),
        ])
        .output()
        .expect("run closed-world check");
    assert!(
        out.status.success(),
        "closed-world check failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_path).expect("read cw.json"))
            .expect("parse cw.json");
    let function = |krate: &str, name: &str| {
        report["crates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["crate_name"] == krate)
            .flat_map(|c| c["functions"].as_array().unwrap())
            .find(|f| f["display_name"] == name)
            .unwrap_or_else(|| panic!("no function `{name}` in the report of `{krate}`"))
            .clone()
    };

    let send = function("cw_b", "send");
    assert_eq!(
        send["allocation_free"], false,
        "`ext::Sink` has impls outside the workspace: {send}"
    );
    // `Shared::len -> <dyn Src>::len -> {Leaf, Shared, Enc<R>, &T}::len`, and
    // `Enc<R>::len -> <R as Src>::len`, `<&T>::len -> <T as Src>::len` back into the same impls:
    // no impl allocates.
    let total = function("cw_a", "total");
    assert_eq!(
        total["allocation_free"], true,
        "every impl of `Src` is allocation-free: {total}"
    );
    // `<Boxed<R> as Fmt>::padded` and `<Wide as Map>::scaled::<T>` are the default methods of
    // `cw_a`, which call the allocating impls of `cw_b`.
    for name in ["total_padded", "total_scaled::<M>"] {
        let f = function("cw_a", name);
        assert_eq!(
            f["allocation_free"], false,
            "an inherited default method of `cw_b` allocates: {f}"
        );
    }
    let probe = function("cw_a", "total_probe");
    assert_eq!(
        probe["allocation_free"], false,
        "the override of the forwarding impl `&T` allocates: {probe}"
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
