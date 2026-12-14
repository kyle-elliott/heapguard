//! The terminal output of runs that take several `cargo check` passes: each crate prints its final
//! diagnostics once, the ones of the report.

use super::cli_bin;
use std::fs;
use std::process::Command;

/// The rustc warnings of a terminal run, sorted: the headline and the `file:line:col` of each.
fn terminal_warnings(stderr: &str) -> Vec<(String, String)> {
    let mut lines = stderr.lines().peekable();
    let mut warnings = Vec::new();
    while let Some(line) = lines.next() {
        if let Some(headline) = line.strip_prefix("warning: ")
            && let Some(location) = lines
                .peek()
                .and_then(|next| next.trim_start().strip_prefix("--> "))
        {
            warnings.push((headline.to_owned(), location.to_owned()));
        }
    }
    warnings.sort();
    warnings
}

/// The diagnostics of a JSON report that the terminal shows, sorted as [`terminal_warnings`]:
/// all but the deallocations (`heap_deallocation` is allowed by default).
fn shown_report_diagnostics(report: &serde_json::Value) -> Vec<(String, String)> {
    let mut diagnostics: Vec<(String, String)> = report["crates"]
        .as_array()
        .expect("crates")
        .iter()
        .flat_map(|c| c["diagnostics"].as_array().expect("diagnostics"))
        .filter(|d| d["category"] != "heap_deallocation")
        .map(|d| {
            let span = &d["span"];
            (
                d["headline"].as_str().expect("headline").to_owned(),
                format!(
                    "{}:{}:{}",
                    span["file"].as_str().expect("file"),
                    span["line"],
                    span["col"]
                ),
            )
        })
        .collect();
    diagnostics.sort();
    diagnostics
}

/// `--mode cached` checks each package on its own, which checks its dependencies again (`traits`
/// with `impls` and `user`). `--closed-world` checks the workspace and then, for two rounds here,
/// only the crates whose `dyn` calls the index of trait implementations closes (`traits`, `impls`,
/// and `user` after its dependency `traits`). Either way the terminal shows the diagnostics of
/// every crate once, those of its last check: of `plain` too, which only the first pass checked.
#[test]
fn cli_several_checks_print_each_crate_once() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"traits\", \"impls\", \"user\", \"plain\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for (name, dep, body) in [
        (
            "traits",
            "",
            r"pub trait Leaf {
    fn make(&self) -> u64;
}

pub trait Codec {
    fn encode(&self) -> u64;
}

pub fn run(codec: &dyn Codec) -> u64 {
    codec.encode()
}
",
        ),
        (
            "impls",
            "traits",
            r"pub struct BoxLeaf;

impl traits::Leaf for BoxLeaf {
    fn make(&self) -> u64 {
        let boxed = Box::new(7u64);
        *boxed
    }
}

pub struct Chain<'a> {
    pub leaf: &'a dyn traits::Leaf,
}

impl traits::Codec for Chain<'_> {
    fn encode(&self) -> u64 {
        self.leaf.make()
    }
}
",
        ),
        (
            "user",
            "traits",
            r"pub fn call_run(codec: &dyn traits::Codec) -> u64 {
    traits::run(codec)
}
",
        ),
        (
            "plain",
            "",
            r"pub fn boxed(x: u64) -> Box<u64> {
    Box::new(x)
}
",
        ),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        let deps = if dep.is_empty() {
            String::new()
        } else {
            format!("\n[dependencies]\n{dep} = {{ path = \"../{dep}\" }}\n")
        };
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
    for closed_world in [&[][..], &["--closed-world"]] {
        let out = Command::new(cli_bin())
            .args(["check", "--mode", "cached"])
            .args(closed_world)
            .arg("--manifest-path")
            .arg(root.join("Cargo.toml"))
            .arg("-o")
            .arg(&report_path)
            .output()
            .expect("run cargo-heapguard check");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "check {closed_world:?} failed:\n{stderr}"
        );

        let report: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&report_path).expect("read the report"))
                .expect("parse the report");
        let expected = shown_report_diagnostics(&report);
        for krate in ["traits", "impls", "user", "plain"] {
            assert!(
                expected
                    .iter()
                    .any(|(_, location)| location.starts_with(&format!("{krate}/"))),
                "expected a diagnostic of `{krate}` in the report of {closed_world:?}: {expected:?}"
            );
        }
        assert_eq!(
            terminal_warnings(&stderr),
            expected,
            "check {closed_world:?}: the terminal must show the diagnostics of the report, each \
             once:\n{stderr}"
        );
    }
}
