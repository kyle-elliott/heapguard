//! A failed build that the pinned nightly causes: the error names the crate and what fixes it.

use super::cli_bin;
use std::fs;
use std::process::Command;

/// The Cargo configuration of the workspaces: crates.io is the directory `vendor`, so the
/// dependencies come from a registry without the network.
const VENDORED_CRATES_IO: &str = r#"[source.crates-io]
replace-with = "vendored"

[source.vendored]
directory = "vendor"
"#;

/// The files of a vendored crate: its manifest, its library, and the checksums of a directory
/// source, which list no file.
fn vendored(name: &str, manifest: &str, lib: &str) -> [(String, String); 3] {
    [
        (format!("vendor/{name}/Cargo.toml"), manifest.to_owned()),
        (format!("vendor/{name}/src/lib.rs"), lib.to_owned()),
        (
            format!("vendor/{name}/.cargo-checksum.json"),
            format!(r#"{{"files":{{}},"package":"{}"}}"#, "0".repeat(64)),
        ),
    ]
}

/// kyle-elliott/heapguard#60: a dependency from crates.io whose release enables an unstable feature
/// that the pinned nightly does not have (`proc-macro2` before 1.0.60), and a dependency whose
/// `rust-version` is newer than the pinned nightly, fail the check with an error that names the
/// crate and the `cargo update` that fixes it, in terminal and JSON output alike; cargo's own errors
/// are shown unchanged. The same feature error in a workspace member keeps the plain error.
#[test]
fn cli_build_failures_of_the_pinned_toolchain_are_explained() {
    let failed = "heapguard error: `cargo check` failed with exit code Some(101)";
    let proc_macro2_hint = "`proc-macro2` 1.0.51 enables an unstable feature that the pinned \
                            toolchain `";
    let proc_macro2_update = "update it: `cargo update -p proc-macro2@1.0.51`, after raising a \
                              version requirement that pins it with `=` (1.0.60 and later build \
                              with this toolchain)";
    for (name, dependency, member_lib, format, expected) in [
        (
            "unknown feature of a dependency, terminal",
            "proc-macro2 = \"=1.0.51\"",
            "",
            "terminal",
            &[
                "error[E0635]: unknown feature `proc_macro_span_shrink`",
                proc_macro2_hint,
                proc_macro2_update,
            ][..],
        ),
        (
            "unknown feature of a dependency, JSON",
            "proc-macro2 = \"=1.0.51\"",
            "",
            "json",
            &[
                "error[E0635]: unknown feature `proc_macro_span_shrink`",
                proc_macro2_hint,
                proc_macro2_update,
            ],
        ),
        (
            "rust-version of a dependency",
            "newdep = \"0.2\"",
            "",
            "json",
            &[
                "  newdep@0.2.0 requires rustc 1.999",
                "`newdep@0.2.0` requires rustc 1.999 (its `rust-version`), newer than rustc ",
                "select an older release: `cargo update -p newdep@0.2.0 --precise <version>`",
            ],
        ),
        (
            "unknown feature of a member",
            "",
            "#![feature(proc_macro_span_shrink)]\n",
            "terminal",
            &["error[E0635]: unknown feature `proc_macro_span_shrink`"],
        ),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let mut files = vec![
            (
                "Cargo.toml".to_owned(),
                format!(
                    "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
                     [dependencies]\n{dependency}\n\n[workspace]\n"
                ),
            ),
            (
                "src/lib.rs".to_owned(),
                format!("{member_lib}pub fn one() -> u8 {{\n    1\n}}\n"),
            ),
            (
                ".cargo/config.toml".to_owned(),
                VENDORED_CRATES_IO.to_owned(),
            ),
        ];
        files.extend(vendored(
            "proc-macro2",
            "[package]\nname = \"proc-macro2\"\nversion = \"1.0.51\"\nedition = \"2021\"\n",
            "#![feature(proc_macro_span, proc_macro_span_shrink)]\n",
        ));
        files.extend(vendored(
            "newdep",
            "[package]\nname = \"newdep\"\nversion = \"0.2.0\"\nedition = \"2021\"\n\
             rust-version = \"1.999\"\n",
            "",
        ));
        for (path, content) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("parent")).unwrap();
            fs::write(path, content).unwrap();
        }

        // In the workspace, so that cargo reads its configuration.
        let out = Command::new(cli_bin())
            .args(["check", "--mode", "fast", "--format", format, "-o"])
            .arg(root.join("report.json"))
            .current_dir(root)
            .output()
            .expect("run cargo-heapguard check");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{name}: exit code:\n{stderr}");
        for text in expected {
            assert!(stderr.contains(text), "{name}: no `{text}` in:\n{stderr}");
        }
        if member_lib.is_empty() {
            assert!(
                stderr.contains(&format!("{failed}\n  ")),
                "{name}: the error must explain the failure:\n{stderr}"
            );
        } else {
            assert!(
                stderr.ends_with(&format!("{failed}\n")),
                "{name}: the error of a member must stay plain:\n{stderr}"
            );
        }
    }
}
