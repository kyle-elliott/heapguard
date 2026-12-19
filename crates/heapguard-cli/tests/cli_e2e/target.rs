//! `--target`: the analysis of another target than the host, with the `cfg` code and the standard
//! library of that target, beside the analyses of the host in one target directory.

use super::{INSTALLED_TARGET as TARGET, cli_bin};
use std::fs;
use std::path::Path;
use std::process::Command;

/// The functions of the crate `app` in the JSON report at `path`: the display name of each, and
/// whether it is allocation-free.
fn app_functions(path: &Path) -> Vec<(String, bool)> {
    let report: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(path).unwrap_or_else(|err| panic!("read {}: {err}", path.display())),
    )
    .expect("JSON report");
    // A workspace report holds `crates`; a crate report is one crate.
    let krate = report["crates"].as_array().map_or(&report, |crates| {
        crates
            .iter()
            .find(|c| c["crate_name"] == "app")
            .unwrap_or_else(|| panic!("no report of `app`: {report}"))
    });
    krate["functions"]
        .as_array()
        .expect("functions")
        .iter()
        .map(|f| {
            (
                f["display_name"].as_str().expect("display name").to_owned(),
                f["allocation_free"] == true,
            )
        })
        .collect()
}

/// kyle-elliott/heapguard#59: `--target` analyzes the `cfg` code of the target with its standard
/// library: `only_on_wasm` allocates through the `vec!` of the target's `alloc`, and
/// `only_on_native` is not compiled. A run for the host in the same target directory analyzes
/// `only_on_native`, and a second run for the target analyzes `app` again (its fingerprints under
/// `<target>/<profile>` are reset as the host's are) while the host's reports stay. The procedural
/// macro of the workspace, which Cargo builds for the host without `RUSTFLAGS`, gets the cap of
/// its lints too: its allocations do not fail the build under `warnings = "deny"`.
#[test]
fn cli_target_analyzes_the_cfg_code_of_another_target() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let files = [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"pm\"]\nresolver = \"2\"\n\n\
             [workspace.lints.rust]\nwarnings = \"deny\"\n",
        ),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [lints]\nworkspace = true\n",
        ),
        (
            "app/src/lib.rs",
            r#"#[cfg(target_arch = "wasm32")]
pub fn only_on_wasm() -> Vec<u8> {
    vec![1, 2, 3]
}

#[cfg(not(target_arch = "wasm32"))]
pub fn only_on_native() -> u8 {
    1
}
"#,
        ),
        (
            "pm/Cargo.toml",
            "[package]\nname = \"pm\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [lib]\nproc-macro = true\n\n[lints]\nworkspace = true\n",
        ),
        (
            "pm/src/lib.rs",
            r"use proc_macro::TokenStream;

#[proc_macro]
pub fn same(input: TokenStream) -> TokenStream {
    input.to_string().parse().unwrap()
}
",
        ),
    ];
    for (path, content) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("parent")).unwrap();
        fs::write(path, content).unwrap();
    }

    let host_report = root.join("target/heapguard/reports/app.app.lib.report.json");
    // The first run prints the diagnostics, those of `pm` included; the others are quiet.
    for (name, target, format, analyzed, absent) in [
        (
            "target",
            Some(TARGET),
            "terminal",
            ("only_on_wasm", false),
            "only_on_native",
        ),
        (
            "host",
            None,
            "json",
            ("only_on_native", true),
            "only_on_wasm",
        ),
        (
            "target again",
            Some(TARGET),
            "json",
            ("only_on_wasm", false),
            "only_on_native",
        ),
    ] {
        let out_path = root.join(format!("{name}.json"));
        let mut cmd = Command::new(cli_bin());
        cmd.args(["check", "--mode", "deep", "--manifest-path"])
            .arg(root.join("Cargo.toml"))
            .args(["--format", format, "-o"])
            .arg(&out_path);
        if let Some(target) = target {
            cmd.args(["--target", target]);
        }
        let out = cmd.output().expect("run cargo-heapguard check");
        assert!(
            out.status.success(),
            "{name}: the check fails:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let functions = app_functions(&out_path);
        assert!(
            functions.contains(&(analyzed.0.to_owned(), analyzed.1)),
            "{name}: `{}` must be analyzed with allocation_free = {}: {functions:?}",
            analyzed.0,
            analyzed.1
        );
        assert!(
            !functions.iter().any(|(f, _)| f == absent),
            "{name}: `{absent}` is not compiled: {functions:?}"
        );
    }
    let functions = app_functions(&host_report);
    assert!(
        functions.iter().any(|(f, _)| f == "only_on_native"),
        "the run for {TARGET} must leave the host's report: {functions:?}"
    );
}
