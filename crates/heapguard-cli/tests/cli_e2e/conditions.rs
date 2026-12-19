//! The conditions of generic functions in the outputs: the effect card, the summary table and the
//! diff of two reports.

use super::cli_bin;
use std::fs;
use std::process::Command;

/// kyle-elliott/heapguard#89: `summary` counts a generic function that is allocation-free under its
/// condition in `FreeIf`. Its effect card (`inspect`) says that it is allocation-free if its
/// conditions are and lists each with its witness. `diff` reports a new condition as a
/// regression that names it, and its removal as an improvement; it refuses a baseline of
/// HeapGuard 0.1.
#[test]
fn cli_conditions_in_the_card_the_summary_and_the_diff() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    let manifest = root.join("Cargo.toml");
    fs::write(
        &manifest,
        "[package]\nname = \"conds\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    let write_lib = |body: &str| {
        fs::write(
            root.join("src/lib.rs"),
            format!(
                "pub fn first_clone<T: Clone + Default>(x: &T, fresh: bool) -> T {{\n    {body}\n}}\n\n\
                 pub fn first_u32(x: &u32) -> u32 {{\n    first_clone(x, false)\n}}\n"
            ),
        )
        .unwrap();
    };
    let run = |args: &[&str]| {
        let out = Command::new(cli_bin())
            .args(args)
            .args(["--mode", "deep", "--manifest-path"])
            .arg(&manifest)
            .output()
            .expect("run cargo-heapguard");
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{args:?} runs:\n{stdout}\n{stderr}");
        stdout
    };
    let diff = |before: &str, after: &str| {
        Command::new(cli_bin())
            .arg("diff")
            .args([root.join(before), root.join(after)])
            .arg("--fail-on-regression")
            .output()
            .expect("run cargo-heapguard diff")
    };

    write_lib("let _ = fresh;\n    x.clone()");
    let before = root.join("before.json");
    let summary = run(&[
        "check",
        "--format",
        "summary",
        "-o",
        before.to_str().unwrap(),
    ]);
    let columns = |row_start: &str| -> Vec<&str> {
        summary
            .lines()
            .find(|line| line.starts_with(row_start))
            .unwrap_or_else(|| panic!("no row `{row_start}` in:\n{summary}"))
            .split_whitespace()
            .take(4)
            .collect()
    };
    assert_eq!(columns("Crate"), ["Crate", "Funcs", "Free", "FreeIf"]);
    assert_eq!(
        columns("conds"),
        ["conds", "3", "2", "1"],
        "`first_u32` and `first_clone::<u32>` are allocation-free, `first_clone::<T>` if its \
         condition is:\n{summary}"
    );

    write_lib("if fresh { T::default() } else { x.clone() }");
    let card = run(&["inspect", "first_clone::<T>"]);
    assert!(
        card.starts_with(
            "conds::first_clone::<T>\n\nAllocation-free if `<T as std::clone::Clone>::clone` and \
             `<T as std::default::Default>::default` are.\n\nEffects:\n"
        ),
        "{card}"
    );
    assert!(
        card.contains(
            "\nConditions:\n    <T as std::clone::Clone>::clone\n        first_clone::<T>()  at \
             src/lib.rs:2:38\n          └─ <T as std::clone::Clone>::clone()\n"
        ),
        "{card}"
    );
    let after = root.join("after.json");
    run(&["check", "--format", "json", "-o", after.to_str().unwrap()]);

    let gained = diff("before.json", "after.json");
    let stdout = String::from_utf8_lossy(&gained.stdout);
    assert!(
        !gained.status.success()
            && stdout.contains(
                "  [-] conds::first_clone::<T> [new conditions] (sites: 0 -> 0)\n      \
                 conditions: +`<T as std::default::Default>::default`\n"
            ),
        "the new condition is a regression:\n{stdout}"
    );
    let lost = diff("after.json", "before.json");
    let stdout = String::from_utf8_lossy(&lost.stdout);
    assert!(
        lost.status.success()
            && stdout.contains(
                "  [+] conds::first_clone::<T> [fewer conditions] (sites: 0 -> 0)\n      \
                 conditions: -`<T as std::default::Default>::default`\n"
            ),
        "the lost condition is an improvement:\n{stdout}"
    );

    fs::write(
        root.join("old.json"),
        r#"{"schema_version": 1, "crates": []}"#,
    )
    .unwrap();
    let old = diff("old.json", "after.json");
    let stderr = String::from_utf8_lossy(&old.stderr);
    assert!(
        !old.status.success()
            && stderr.contains("the baseline report has schema 1")
            && stderr.contains("regenerate it with cargo-heapguard"),
        "a report of HeapGuard 0.1 does not compare:\n{stderr}"
    );
}

/// kyle-elliott/heapguard#89: a generic function that two generic callers call under different
/// bounds has the conditions of each caller's bounds: under `J: Iterator<Item = u32>` the clone of
/// an item resolves, under `J: Iterator` it is a condition of `b::<J>`. So the instance of `b`
/// that another member analyzes through the summary of `a` clones its `String`s.
#[test]
fn cli_generic_callee_keeps_the_conditions_of_each_callers_bounds() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    };
    for (dir, manifest, lib) in [
        (
            "a",
            package("a"),
            "pub fn dup_first<I: Iterator>(mut i: I) -> Option<(I::Item, I::Item)>\n\
             where\n    I::Item: Clone,\n{\n    let x = i.next()?;\n    Some((x.clone(), x))\n}\n\n\
             pub fn a<J: Iterator<Item = u32>>(j: J) -> Option<(u32, u32)> {\n    dup_first(j)\n}\n\n\
             pub fn b<J: Iterator>(j: J) -> Option<(J::Item, J::Item)>\nwhere\n    J::Item: Clone,\n{\n    \
             dup_first(j)\n}\n",
        ),
        (
            "user",
            package("user") + "[dependencies]\na = { path = \"../a\" }\n",
            "pub fn use_b(v: Vec<String>) -> Option<(String, String)> {\n    a::b(v.into_iter())\n}\n",
        ),
    ] {
        fs::create_dir_all(root.join(dir).join("src")).unwrap();
        fs::write(root.join(dir).join("Cargo.toml"), manifest).unwrap();
        fs::write(root.join(dir).join("src/lib.rs"), lib).unwrap();
    }
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"user\"]\nresolver = \"2\"\n",
    )
    .unwrap();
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
        .arg(root.join("Cargo.toml"))
        .output()
        .expect("run cargo-heapguard check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "`check` runs:\n{stderr}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let entry = |krate: &str, list: &str, key: &str| {
        report["crates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["crate_name"] == krate)
            .flat_map(|c| c[list].as_array().cloned().unwrap_or_default())
            .find(|f| f["key"] == key)
            .unwrap_or_else(|| panic!("no `{key}` in the {list} of `{krate}`: {report}"))
    };
    let texts = |f: &serde_json::Value| -> Vec<String> {
        f["conditions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| c["text"].as_str().unwrap().to_owned())
            .collect()
    };
    let clone = "<<J as std::iter::Iterator>::Item as std::clone::Clone>::clone".to_owned();
    let b = entry("a", "functions", "b::<J>");
    assert!(texts(&b).contains(&clone), "{b}");
    let a = entry("a", "functions", "a::<J>");
    assert!(!texts(&a).iter().any(|text| text.contains("Clone")), "{a}");
    let instance = entry(
        "user",
        "instances",
        "a::b::<std::vec::IntoIter<std::string::String>>",
    );
    assert_eq!(instance["allocation_free"], false, "{instance}");
    let use_b = entry("user", "functions", "use_b");
    assert!(
        use_b["effects"]["may"]
            .as_str()
            .is_some_and(|may| may.split(" | ").any(|effect| effect == "ALLOCATE")),
        "`use_b` clones a `String`: {use_b}"
    );
}
