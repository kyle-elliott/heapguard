//! End-to-end tests of `cargo heapguard` on generated workspaces.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;

mod closed_world;
mod cold;
mod conditions;
mod contracts;
mod crate_names;
mod dependencies;
mod doctor;
mod foreign;
mod formatting;
mod gates;
mod generic_targets;
mod models;
mod output;
mod rules;
mod target;
mod toolchain;
mod workspace;

/// The target besides the host whose standard library `rust-toolchain.toml` installs.
const INSTALLED_TARGET: &str = "wasm32-unknown-unknown";

/// `cargo-heapguard` of this build. It runs the lint library and the Dylint driver beside it, which
/// `cargo test` does not build (a `cdylib` and another package's binary): build them here, so the
/// tests never run a stale lint.
fn cli_bin() -> PathBuf {
    static BUILT: Once = Once::new();
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_cargo-heapguard"));
    BUILT.call_once(|| {
        // `<target>/<profile>/cargo-heapguard`
        let target = bin.ancestors().nth(2).expect("target directory");
        let profile = bin
            .parent()
            .and_then(Path::file_name)
            .expect("profile directory");
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let mut cmd = Command::new(&cargo);
        cmd.args([
            "build",
            "-p",
            "heapguard_lint",
            "-p",
            "heapguard-driver",
            "--target-dir",
        ])
        .arg(target)
        .current_dir(&workspace);
        if profile == "release" {
            cmd.arg("--release");
        }
        let status = cmd
            .status()
            .expect("run `cargo build` of the lint and the driver");
        assert!(
            status.success(),
            "`cargo build -p heapguard_lint -p heapguard-driver` failed"
        );
        copy_lint_library_beside(&cargo, &workspace, target, profile);
    });
    bin
}

/// Copies the lint library of this build (`heapguard_lint@<toolchain>`) to `<target>/<profile>`,
/// where `cargo-heapguard` looks for it. `dylint-link` writes it beside the intermediates: under a
/// configured `build.build-dir` that is `<build-dir>/<profile>`, and an older copy beside the
/// binary would win.
fn copy_lint_library_beside(
    cargo: &std::ffi::OsStr,
    workspace: &Path,
    target: &Path,
    profile: &std::ffi::OsStr,
) {
    let out = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(workspace)
        .output()
        .expect("run `cargo metadata`");
    assert!(out.status.success(), "`cargo metadata` failed");
    let metadata: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("`cargo metadata` output");
    let Some(build_dir) = metadata["build_directory"].as_str() else {
        return;
    };
    let built = Path::new(build_dir).join(profile);
    let beside = target.join(profile);
    if built == beside {
        return;
    }
    let prefix = format!("{}heapguard_lint@", std::env::consts::DLL_PREFIX);
    for entry in fs::read_dir(&built)
        .expect("read the build directory")
        .flatten()
    {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(&prefix) {
            fs::copy(entry.path(), beside.join(&name)).expect("copy the lint library");
        }
    }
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
        r"pub fn pure_add(a: u64, b: u64) -> u64 {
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
",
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
        r"pub fn calls_free_dep(x: u64) -> u64 {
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
",
    )
    .unwrap();

    dir
}
