//! `--closed-world`: the workspace index of trait implementations, the rounds that check the
//! affected packages again with it, and `--open-trait`.

use super::cli_bin;
use std::fs;
use std::process::Command;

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

pub fn box_pure_codec(c: &dyn PureCodec, x: u64) -> Box<u64> {
    Box::new(c.encode(x))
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
    let open_json_path = root.join("open.json");
    let open_out = Command::new(cli_bin())
        .args([
            "check",
            "--mode",
            "cached",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--format",
            "json",
            "-o",
            open_json_path.to_str().unwrap(),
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

    // 4. `box_pure_codec` allocates in both reports and has an unknown effect only in the open
    //    world: diff sees it become complete, and the other way unknown, a regression (#52).
    let diff = |from: &std::path::Path, to: &std::path::Path| {
        let out = Command::new(cli_bin())
            .args(["diff", "--format", "json", "--fail-on-regression"])
            .args([from, to])
            .output()
            .expect("run heapguard diff");
        let d: serde_json::Value = serde_json::from_slice(&out.stdout).expect("parse diff JSON");
        let kind = |list: &str| {
            d[list].as_array().unwrap().iter().find_map(|e| {
                (e["function"] == "box_pure_codec").then(|| e["kind"].as_str().unwrap().to_owned())
            })
        };
        (out.status.code(), kind("regressions"), kind("improvements"))
    };
    let (_, regression, improvement) = diff(&open_json_path, &cw_json_path);
    assert_eq!(
        (regression, improvement.as_deref()),
        (None, Some("became_complete"))
    );
    let (code, regression, improvement) = diff(&cw_json_path, &open_json_path);
    assert_eq!(
        (code, regression.as_deref(), improvement),
        (Some(1), Some("became_unknown"), None)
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
