//! The output of runs: the terminal output of runs that take several `cargo check` passes, where
//! each crate prints its final diagnostics once, the ones of the report, and the source locations
//! that the report gives.

use super::cli_bin;
use std::fs;
use std::path::Path;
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

/// kyle-elliott/heapguard#39: the `byte_start..byte_end` of a diagnostic in the JSON report is the
/// expression in its file as it is on disk: in a module file, which the compiler loads after the
/// crate root, and after a byte order mark and `\r\n` line ends, which the compiler drops.
#[test]
fn cli_report_span_bytes_are_offsets_in_the_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"offsets\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "//! The crate root, whose text comes before `m.rs` in the compiler's source map.\n\n\
         pub mod m;\n",
    )
    .unwrap();
    let module = "\u{feff}pub fn in_module() -> Vec<u8> {\r\n    vec![1, 2, 3]\r\n}\r\n";
    fs::write(root.join("src/m.rs"), module).unwrap();
    let report_path = root.join("report.json");
    let out = Command::new(cli_bin())
        .arg("check")
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .args(["--format", "json", "-o"])
        .arg(&report_path)
        .output()
        .expect("run cargo-heapguard check");
    assert!(
        out.status.success(),
        "check failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&report_path).expect("read the report"))
            .expect("parse the report");
    let spans: Vec<&serde_json::Value> = report["crates"]
        .as_array()
        .expect("crates")
        .iter()
        .flat_map(|c| c["diagnostics"].as_array().expect("diagnostics"))
        .map(|d| &d["span"])
        .filter(|span| span["file"].as_str().expect("file").replace('\\', "/") == "src/m.rs")
        .collect();
    assert!(!spans.is_empty(), "a diagnostic in `src/m.rs`: {report}");
    for span in spans {
        let offset = |field: &str| {
            usize::try_from(span[field].as_u64().expect(field)).expect("an offset in memory")
        };
        assert_eq!(
            module.get(offset("byte_start")..offset("byte_end")),
            Some("vec![1, 2, 3]"),
            "the bytes of {span} in `src/m.rs`"
        );
    }
}

/// Writes a workspace of four members into `root`: `traits` with its workspace traits and a `dyn`
/// call, `impls` with their impls (one of which makes a `dyn` call itself), `user` that calls
/// `traits` without a `dyn` call of its own, and the independent `plain`.
fn write_workspace(root: &Path) {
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
}

/// `--mode cached` checks each package on its own, which checks its dependencies again (`traits`
/// with `impls` and `user`). `--closed-world` checks the workspace and then, for two rounds here,
/// only the crates whose `dyn` calls the index of trait implementations closes (`traits`, `impls`,
/// and `user` after its dependency `traits`). Either way the terminal shows the diagnostics of
/// every crate once, those of its last check: of `plain` too, which only the first pass checked.
/// Each run starts from a fresh workspace, with nothing for cargo to replay.
#[test]
fn cli_several_checks_print_each_crate_once() {
    for closed_world in [&[][..], &["--closed-world"]] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        write_workspace(root);
        let report_path = root.join("report.json");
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
