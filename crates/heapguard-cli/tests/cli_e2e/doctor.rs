//! `cargo heapguard doctor`: the report of the toolchain, the lint library and the driver that an
//! analysis runs with.

use super::{INSTALLED_TARGET, cli_bin};
use std::env::consts::{DLL_PREFIX, DLL_SUFFIX, EXE_SUFFIX};
use std::fs;
use std::path::Path;
use std::process::Command;

/// A toolchain that no rustup installation has.
const MISSING_TOOLCHAIN: &str = "nightly-1999-01-01";

/// A target that no toolchain has a standard library for.
const MISSING_TARGET: &str = "heapguard-unknown-none";

/// The checks of the self-check: the rules of HeapGuard that depend on the toolchain, and the data
/// of the C libraries against the specs and the crates that bind them (kyle-elliott/heapguard#92).
const SELF_CHECKS: [&str; 4] = [
    "std spelling",
    "model specs",
    "signature guard",
    "C library data",
];

/// Asserts that the self-check of `report` ran each of [`SELF_CHECKS`] and that each covered items
/// and found no problem: the rules of HeapGuard that depend on the toolchain hold on it.
fn assert_self_check_passed(name: &str, report: &serde_json::Value) {
    let run = &report["self_check"];
    let checks = run["checks"].as_array();
    assert!(
        run["error"].is_null()
            && checks.is_some_and(|checks| {
                checks
                    .iter()
                    .map(|check| check["name"].as_str())
                    .eq(SELF_CHECKS.map(Some))
                    && checks.iter().all(|check| {
                        check["checked"].as_u64().is_some_and(|n| n > 0)
                            && check["problems"].as_array().is_some_and(Vec::is_empty)
                    })
            }),
        "{name}: the self-check must run {SELF_CHECKS:?} and pass with 0 problems: {report:#}"
    );
}

/// Each part of the report, with the key of its path.
const PARTS: [(&str, &str); 3] = [
    ("toolchain", "rustc"),
    ("lint_library", "path"),
    ("driver", "path"),
];

/// An installed `cargo-heapguard` (an executable with its lint library beside it, outside a target
/// directory) runs the driver installed for its toolchain under `$DYLINT_HOME`, not the one of the
/// workspace it was compiled in nor the one in `target/release` of the current directory
/// (kyle-elliott/heapguard#32). The parts are hard links of this build's, in a directory of the target
/// directory.
#[test]
fn cli_installed_binary_runs_the_installed_driver() {
    let built = cli_bin();
    let built_dir = built.parent().expect("profile directory");
    let target = built_dir.parent().expect("target directory");
    let tmp = tempfile::Builder::new()
        .prefix("installed-")
        .tempdir_in(target)
        .expect("tempdir in the target directory");
    let link = |from: &Path, to: &Path| {
        fs::create_dir_all(to.parent().expect("parent")).expect("create directory");
        fs::hard_link(from, to)
            .unwrap_or_else(|err| panic!("link {} to {}: {err}", from.display(), to.display()));
    };

    let bin = tmp.path().join("bin");
    let installed = bin.join(built.file_name().expect("executable name"));
    link(&built, &installed);
    let prefix = format!("{DLL_PREFIX}heapguard_lint@");
    let lint_lib = fs::read_dir(built_dir)
        .expect("read the profile directory")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| name.starts_with(&prefix))
        .expect("the lint library beside cargo-heapguard");
    link(&built_dir.join(&lint_lib), &bin.join(&lint_lib));
    let toolchain = lint_lib
        .strip_prefix(&prefix)
        .and_then(|name| name.strip_suffix(DLL_SUFFIX))
        .expect("the toolchain of the lint library");

    let driver_name = format!("dylint-driver{EXE_SUFFIX}");
    let driver = built_dir.join(&driver_name);
    let dylint_home = tmp.path().join("dylint");
    let installed_driver = dylint_home
        .join("drivers")
        .join(toolchain)
        .join(&driver_name);
    link(&driver, &installed_driver);
    let work = tmp.path().join("work");
    link(&driver, &work.join("target/release").join(&driver_name));

    let out = Command::new(&installed)
        .args(["doctor", "--json"])
        .current_dir(&work)
        .env("DYLINT_HOME", &dylint_home)
        .env_remove("HEAPGUARD_TOOLCHAIN")
        .env_remove("HEAPGUARD_LINT_LIB")
        .output()
        .expect("run the installed cargo-heapguard doctor --json");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|err| {
        panic!(
            "`doctor --json` printed no JSON ({err}):\n{}",
            String::from_utf8_lossy(&out.stdout)
        )
    });
    assert_eq!(
        report["driver"]["path"],
        installed_driver.to_str().expect("UTF-8 path"),
        "{report:#}"
    );
    assert_eq!(
        report["lint_library"]["path"],
        bin.join(&lint_lib).to_str().expect("UTF-8 path"),
        "{report:#}"
    );
}

/// `doctor --json` reports every part, the failed ones with their error, and fails when one does
/// not resolve; when they resolve, the self-check of the lint passes, else it does not run.
/// `cli_bin` has the lint library and the driver beside it; the lint library of a missing
/// toolchain is nowhere.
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
        if ok {
            assert_self_check_passed(name, &report);
        } else {
            assert!(report["self_check"].is_null(), "{name}: {report:#}");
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

/// kyle-elliott/heapguard#59: `doctor --target` reports the standard library of the target, and
/// fails with the command that installs it when the toolchain has none. The self-check passes on
/// the standard library of the target.
#[test]
fn cli_doctor_checks_the_standard_library_of_a_target() {
    for (target, installed) in [(INSTALLED_TARGET, true), (MISSING_TARGET, false)] {
        let out = Command::new(cli_bin())
            .args(["doctor", "--json", "--target", target])
            .env_remove("HEAPGUARD_TOOLCHAIN")
            .env_remove("HEAPGUARD_LINT_LIB")
            .output()
            .expect("run cargo-heapguard doctor --json --target");
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|err| {
            panic!(
                "{target}: `doctor --json` printed no JSON ({err}):\n{}",
                String::from_utf8_lossy(&out.stdout)
            )
        });
        assert_eq!(
            out.status.success(),
            installed,
            "{target}: exit code of {report:#}"
        );
        let check = &report["target"];
        assert_eq!(check["name"], target, "{report:#}");
        if installed {
            assert!(
                check["std"]
                    .as_str()
                    .is_some_and(|dir| Path::new(dir).is_dir())
                    && check["error"].is_null(),
                "{target}: the standard library must resolve to a directory: {report:#}"
            );
            assert_self_check_passed(target, &report);
        } else {
            let toolchain = report["toolchain"]["name"]
                .as_str()
                .expect("toolchain name");
            let install = format!("rustup target add --toolchain {toolchain} {target}");
            assert!(
                check["std"].is_null()
                    && check["error"]
                        .as_str()
                        .is_some_and(|error| error.contains(&install)),
                "{target}: the error must name `{install}`: {report:#}"
            );
        }
    }
}
