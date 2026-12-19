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
