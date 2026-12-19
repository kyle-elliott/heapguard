//! Runs of `--mode cached` that summarize the dependencies outside the workspace.

use super::cli_bin;
use std::fs;
use std::process::Command;

/// kyle-elliott/heapguard#85: `--mode cached` summarizes a dependency outside the workspace when it
/// builds it, beside its artifacts: `buffer` allocates through `outside::make` and `sum` allocates
/// nothing, also in a later run that finds `outside` fresh. A rule that changes the summary of a
/// dependency (`inner::zeros`) has the dependencies built and summarized again, and counts once,
/// although `a` reads the summaries of `inner` both directly and through those of `outside`. The
/// frames that come from the summaries name the items of `outside` and `inner` as `a` does, the
/// private `inner::zeros` too, through the summary of `outside` that spliced those of `inner`.
#[test]
fn cli_cached_mode_summarizes_dependencies_outside_the_workspace() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    };
    for (dir, manifest, lib) in [
        (
            "ws/a",
            package("a")
                + "[dependencies]\noutside = { path = \"../../outside\" }\n\
                   inner = { path = \"../../inner\" }\n",
            "pub fn buffer(n: usize) -> usize { outside::make(n).len() }\n\
             pub fn sum(a: usize, b: usize) -> usize { outside::add(a, b) }\n\
             pub fn size() -> usize { inner::size() }\n",
        ),
        (
            "outside",
            package("outside") + "[dependencies]\ninner = { path = \"../inner\" }\n",
            "pub fn make(n: usize) -> Vec<u8> { inner::fill(n) }\n\
             pub fn add(a: usize, b: usize) -> usize { a.wrapping_add(b) }\n",
        ),
        (
            "inner",
            package("inner"),
            "pub fn fill(n: usize) -> Vec<u8> { zeros(n) }\n\
             fn zeros(n: usize) -> Vec<u8> { vec![0; n] }\n\
             pub fn size() -> usize { 8 }\n",
        ),
    ] {
        fs::create_dir_all(root.join(dir).join("src")).unwrap();
        fs::write(root.join(dir).join("Cargo.toml"), manifest).unwrap();
        fs::write(root.join(dir).join("src/lib.rs"), lib).unwrap();
    }
    let ws = root.join("ws");
    fs::write(ws.join("Cargo.toml"), "[workspace]\nmembers = [\"a\"]\n").unwrap();
    let report_path = root.join("report.json");
    let check = |rules: &[&str]| {
        let out = Command::new(cli_bin())
            .args([
                "check",
                "--mode",
                "cached",
                "--workspace",
                "--format",
                "json",
            ])
            .arg("--manifest-path")
            .arg(ws.join("Cargo.toml"))
            .arg("-o")
            .arg(&report_path)
            .args(rules)
            .output()
            .expect("run cargo-heapguard check");
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "`check` runs:\n{stderr}");
        let report: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
        let function = |key: &str| {
            report["crates"][0]["functions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["key"] == key)
                .cloned()
                .unwrap_or_else(|| panic!("no `{key}` in the report: {report}"))
        };
        let rule_matches = report["crates"][0]["rule_matches"].clone();
        (function("buffer"), function("sum"), stderr, rule_matches)
    };
    // The summaries of `outside`, beside its artifacts in the build directory of the mode.
    let summary_modified = || {
        let mut dirs = vec![ws.join("target/heapguard/cached")];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if path.is_dir() {
                    dirs.push(path);
                } else if name.starts_with("liboutside-") && name.ends_with(".heapguard.json") {
                    return entry.metadata().unwrap().modified().unwrap();
                }
            }
        }
        panic!("no summaries of `outside`");
    };

    let mut built = None;
    for run in ["first", "fresh"] {
        let (buffer, sum, _, _) = check(&[]);
        assert!(
            buffer["allocation_free"] == false && buffer["effects"]["incomplete"] == false,
            "{run} run: `buffer` allocates through the summary of `outside`: {buffer}"
        );
        assert_eq!(
            buffer["primary_witness"].as_array().unwrap()[..4],
            ["buffer", "outside::make", "inner::fill", "inner::zeros"],
            "{run} run: {buffer}"
        );
        assert!(
            sum["allocation_free"] == true,
            "{run} run: `sum` allocates nothing: {sum}"
        );
        let modified = summary_modified();
        assert!(
            built.is_none_or(|first| first == modified),
            "the second run finds `outside` fresh"
        );
        built = Some(modified);
    }

    let (buffer, _, stderr, rule_matches) = check(&["--assume-alloc-free", "inner::zeros"]);
    assert!(
        buffer["allocation_free"] == true,
        "the rule changes the summaries of `inner` and `outside`: {buffer}"
    );
    assert!(
        !stderr.contains("matched no function"),
        "the rule matches in the analysis of `inner`:\n{stderr}"
    );
    assert_eq!(
        rule_matches,
        serde_json::json!([{"flag": "assume_alloc_free", "rule": "inner::zeros", "matches": 1}]),
        "the one call of `zeros` in `inner` counts once"
    );
}
