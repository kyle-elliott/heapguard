//! `cargo heapguard doctor`: the report of the toolchain, the lint library and the driver that an
//! analysis runs with.

use super::cli_bin;
use std::path::Path;
use std::process::Command;

/// A toolchain that no rustup installation has.
const MISSING_TOOLCHAIN: &str = "nightly-1999-01-01";

/// Each part of the report, with the key of its path.
const PARTS: [(&str, &str); 3] = [
    ("toolchain", "rustc"),
    ("lint_library", "path"),
    ("driver", "path"),
];

/// `doctor --json` reports every part, the failed ones with their error, and fails when one does
/// not resolve. `cli_bin` has the lint library and the driver beside it; the lint library of a
/// missing toolchain is nowhere.
#[test]
fn cli_doctor_reports_every_part() {
    let version = Command::new(cli_bin())
        .arg("--version")
        .output()
        .expect("run cargo-heapguard --version");
    let version = String::from_utf8(version.stdout).expect("UTF-8 version");
    let version = version
        .trim_end()
        .strip_prefix("cargo-heapguard ")
        .unwrap_or_else(|| panic!("`--version` printed `{version}`"));

    for (name, toolchain, source, failed) in [
        ("installed", None, "lint_library", &[][..]),
        (
            "missing toolchain",
            Some(MISSING_TOOLCHAIN),
            "env",
            &["toolchain", "lint_library"][..],
        ),
    ] {
        let mut cmd = Command::new(cli_bin());
        cmd.args(["doctor", "--json"])
            .env_remove("HEAPGUARD_LINT_LIB");
        match toolchain {
            Some(toolchain) => cmd.env("HEAPGUARD_TOOLCHAIN", toolchain),
            None => cmd.env_remove("HEAPGUARD_TOOLCHAIN"),
        };
        let out = cmd.output().expect("run cargo-heapguard doctor --json");
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|err| {
            panic!(
                "{name}: `doctor --json` printed no JSON ({err}):\n{}",
                String::from_utf8_lossy(&out.stdout)
            )
        });

        let ok = failed.is_empty();
        assert_eq!(
            out.status.code(),
            Some(i32::from(!ok)),
            "{name}: exit code of {report:#}"
        );
        assert_eq!(report["ok"], ok, "{name}: {report:#}");
        assert_eq!(report["version"], version, "{name}: {report:#}");
        assert_eq!(report["toolchain"]["source"], source, "{name}: {report:#}");
        if let Some(toolchain) = toolchain {
            assert_eq!(report["toolchain"]["name"], toolchain, "{name}: {report:#}");
        }
        for (part, path_key) in PARTS {
            let check = &report[part];
            if failed.contains(&part) {
                assert!(
                    check[path_key].is_null() && check["error"].is_string(),
                    "{name}: {part} must fail with an error: {report:#}"
                );
            } else {
                let path = check[path_key]
                    .as_str()
                    .unwrap_or_else(|| panic!("{name}: no {part} {path_key}: {report:#}"));
                assert!(
                    Path::new(path).is_file() && check["error"].is_null(),
                    "{name}: {part} must resolve to an existing file: {report:#}"
                );
            }
        }
    }
}
