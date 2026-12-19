//! `cargo heapguard doctor`: resolves the toolchain, the lint library and the Dylint driver as an
//! analysis does ([`crate::runtime`]), and the standard library of a `--target`, runs the
//! self-check of the lint on a generated crate when they resolve, and reports each part, the failed
//! ones too.

use crate::VERSION;
use crate::args::DoctorArgs;
use crate::runtime::{
    LintedCrates, RuntimeEnv, ToolchainSource, find_driver, find_lint_library, find_target_std,
    requested_toolchain, resolve_toolchain,
};
use anyhow::{Context, Result, anyhow, bail};
use heapguard_report::{CONFIG_PATH_ENV, SELF_CHECK_ENV, SelfCheck, SelfCheckReport};
use serde::Serialize;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The manifest of the crate that the self-check compiles, a workspace of its own.
const SELF_CHECK_MANIFEST: &str = "[package]
name = \"heapguard_self_check\"
version = \"0.0.0\"
edition = \"2024\"

[lib]
path = \"lib.rs\"

[workspace]
";

/// The source of the crate that the self-check compiles: it loads `std` and `proc_macro`, whose
/// items the rules of HeapGuard name.
const SELF_CHECK_LIB: &str =
    "//! The crate that `cargo heapguard doctor` runs the self-check of the lint on.

extern crate proc_macro;
";

/// The last lines of the error output of a failed `cargo check` of the self-check that its error
/// shows: the compiler's error, without the whole build log.
const SELF_CHECK_ERROR_LINES: usize = 20;

/// The parts that an analysis runs with, as `doctor` reports them.
#[derive(Debug, Serialize)]
struct DoctorReport {
    /// Every part resolves.
    ok: bool,
    /// The version of this executable, with its commit.
    version: &'static str,
    /// The toolchain.
    toolchain: ToolchainCheck,
    /// The lint library.
    lint_library: PartCheck,
    /// The Dylint driver.
    driver: PartCheck,
    /// The standard library of `--target`, when `doctor` gets one.
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<TargetCheck>,
    /// The self-check of the lint on a generated crate, when the parts resolve.
    #[serde(skip_serializing_if = "Option::is_none")]
    self_check: Option<SelfCheckRun>,
}

/// The self-check of [`DoctorReport`]: the lint verifies the rules of HeapGuard that depend on the
/// toolchain on the crates that a generated crate loads, for `--target` when it names a target
/// whose standard library is installed, else for the host.
#[derive(Debug, Serialize)]
struct SelfCheckRun {
    /// Each check, with the number of items that it covered and its problems.
    checks: Vec<SelfCheck>,
    /// Why the self-check did not run.
    error: Option<String>,
}

impl SelfCheckRun {
    /// Runs the self-check with the parts of `rt`, for `target` or the host.
    fn run(rt: &RuntimeEnv, target: Option<&str>) -> Self {
        match run_self_check(rt, target) {
            Ok(report) => Self {
                checks: report.checks,
                error: None,
            },
            Err(err) => Self {
                checks: Vec::new(),
                error: Some(format!("{err:#}")),
            },
        }
    }

    /// The self-check ran and found no problem.
    fn passed(&self) -> bool {
        self.error.is_none() && self.checks.iter().all(|check| check.problems.is_empty())
    }
}

/// Compiles a generated crate with the lint in its self-check mode ([`SELF_CHECK_ENV`]), for
/// `target` or the host, and reads the report that the lint writes.
fn run_self_check(rt: &RuntimeEnv, target: Option<&str>) -> Result<SelfCheckReport> {
    let dir = tempfile::Builder::new()
        .prefix("heapguard-doctor-")
        .tempdir()
        .context("failed to create the directory of the self-check crate")?;
    let root = dir.path();
    let manifest = root.join("Cargo.toml");
    fs::write(&manifest, SELF_CHECK_MANIFEST).context("failed to write the self-check crate")?;
    fs::write(root.join("lib.rs"), SELF_CHECK_LIB)
        .context("failed to write the self-check crate")?;
    let report_path = root.join("self-check.json");
    let target_dir = root.join("target");
    // A configured `build.build-dir` would keep the build outside the directory of the crate.
    let build_dir = toml::Value::String(target_dir.to_string_lossy().into_owned());
    let mut cmd = rt.cargo_with_lint(LintedCrates::Members)?;
    cmd.args(["check", "--quiet", "--manifest-path"])
        .arg(&manifest)
        .arg("--target-dir")
        .arg(&target_dir)
        .arg("--config")
        .arg(format!("build.build-dir={build_dir}"))
        .current_dir(root)
        .env(SELF_CHECK_ENV, &report_path)
        .env_remove(CONFIG_PATH_ENV);
    if let Some(target) = target {
        cmd.args(["--target", target]);
    }
    let out = cmd
        .output()
        .context("failed to run `cargo check` of the self-check crate")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = stderr.lines().collect();
        bail!(
            "`cargo check` of the self-check crate failed with exit code {:?}:\n{}",
            out.status.code(),
            lines[lines.len().saturating_sub(SELF_CHECK_ERROR_LINES)..].join("\n")
        );
    }
    SelfCheckReport::load_json(&report_path).context("the lint wrote no self-check")
}

/// The target of [`DoctorReport`].
#[derive(Debug, Serialize)]
struct TargetCheck {
    /// The target, as `--target` names it.
    name: String,
    /// The directory of its standard library, when it is installed. Null for a target
    /// specification file, whose standard library Cargo builds (`-Zbuild-std`), and on an error.
    std: Option<PathBuf>,
    /// Why the standard library is not found, with the command that installs it.
    error: Option<String>,
}

/// The toolchain of [`DoctorReport`].
#[derive(Debug, Serialize)]
struct ToolchainCheck {
    /// The full name of the toolchain when `rustup` resolves it, else the requested name.
    name: String,
    /// Where the requested name comes from.
    source: ToolchainSource,
    /// The `rustc` of the toolchain, when it resolves.
    rustc: Option<PathBuf>,
    /// Why the toolchain does not resolve, with its causes.
    error: Option<String>,
}

/// A file of [`DoctorReport`]: its path, or why it is not found.
#[derive(Debug, Serialize)]
struct PartCheck {
    /// The path of the file, when it is found.
    path: Option<PathBuf>,
    /// Why the file is not found, with its causes.
    error: Option<String>,
}

impl PartCheck {
    /// The check of a lookup that `found` holds the result of.
    fn of(found: Result<PathBuf>) -> Self {
        match found {
            Ok(path) => Self {
                path: Some(path),
                error: None,
            },
            Err(err) => Self {
                path: None,
                error: Some(format!("{err:#}")),
            },
        }
    }
}

impl DoctorReport {
    /// Resolves each part, and the standard library of `target`; a failed one leaves the others to
    /// resolve.
    fn resolve(target: Option<&str>) -> Self {
        let (requested, source) = requested_toolchain();
        let resolved = resolve_toolchain(&requested);
        let target = target.map(|name| {
            let std = match &resolved {
                Ok(toolchain) => find_target_std(&toolchain.name, &toolchain.bin, name),
                Err(_) => Err(anyhow!("the toolchain does not resolve")),
            };
            match std {
                Ok(std) => TargetCheck {
                    name: name.to_owned(),
                    std,
                    error: None,
                },
                Err(err) => TargetCheck {
                    name: name.to_owned(),
                    std: None,
                    error: Some(format!("{err:#}")),
                },
            }
        });
        let bin = resolved
            .as_ref()
            .ok()
            .map(|toolchain| toolchain.bin.clone());
        let toolchain = match resolved {
            Ok(toolchain) => ToolchainCheck {
                name: toolchain.name,
                source,
                rustc: Some(toolchain.rustc),
                error: None,
            },
            Err(err) => ToolchainCheck {
                name: requested,
                source,
                rustc: None,
                error: Some(format!("{err:#}")),
            },
        };
        let lint_library = PartCheck::of(find_lint_library(&toolchain.name));
        let driver = PartCheck::of(find_driver(&toolchain.name));
        let self_check = match (bin, &lint_library.path, &driver.path) {
            (Some(toolchain_bin), Some(lint_lib_path), Some(driver_path))
                if target.as_ref().is_none_or(|t| t.error.is_none()) =>
            {
                let rt = RuntimeEnv {
                    toolchain: toolchain.name.clone(),
                    toolchain_bin,
                    driver_path: driver_path.clone(),
                    lint_lib_path: lint_lib_path.clone(),
                };
                let installed = target
                    .as_ref()
                    .filter(|t| t.std.is_some())
                    .map(|t| t.name.as_str());
                Some(SelfCheckRun::run(&rt, installed))
            }
            _ => None,
        };
        Self {
            ok: toolchain.error.is_none()
                && lint_library.error.is_none()
                && driver.error.is_none()
                && target.as_ref().is_none_or(|t| t.error.is_none())
                && self_check.as_ref().is_some_and(SelfCheckRun::passed),
            version: VERSION,
            toolchain,
            lint_library,
            driver,
            target,
            self_check,
        }
    }

    /// The terminal report: one fact per line, then `ok` or each failure.
    fn render(&self) -> String {
        let shown = |path: Option<&Path>| {
            path.map_or_else(|| "not found".to_owned(), |p| p.display().to_string())
        };
        let source = match self.toolchain.source {
            ToolchainSource::Env => "HEAPGUARD_TOOLCHAIN",
            ToolchainSource::LintLibrary => "the lint library beside cargo-heapguard",
            ToolchainSource::Default => "the default",
        };
        let mut out = String::new();
        let _ = writeln!(out, "version:      {}", self.version);
        let _ = writeln!(out, "toolchain:    {}", self.toolchain.name);
        let _ = writeln!(out, "source:       {source}");
        let _ = writeln!(
            out,
            "rustc:        {}",
            shown(self.toolchain.rustc.as_deref())
        );
        let _ = writeln!(
            out,
            "lint library: {}",
            shown(self.lint_library.path.as_deref())
        );
        let _ = writeln!(out, "driver:       {}", shown(self.driver.path.as_deref()));
        if let Some(target) = &self.target {
            let std = match (&target.std, &target.error) {
                (None, None) => "built by Cargo (`-Zbuild-std`)".to_owned(),
                (std, _) => shown(std.as_deref()),
            };
            let _ = writeln!(out, "target:       {}", target.name);
            let _ = writeln!(out, "target std:   {std}");
        }
        if let Some(run) = &self.self_check {
            for check in &run.checks {
                let _ = writeln!(
                    out,
                    "self-check:   {}: {} items, {} problems",
                    check.name,
                    check.checked,
                    check.problems.len()
                );
            }
        }
        if self.ok {
            let _ = writeln!(out, "ok");
        }
        for (part, error) in [
            ("toolchain", self.toolchain.error.as_ref()),
            ("lint library", self.lint_library.error.as_ref()),
            ("driver", self.driver.error.as_ref()),
            (
                "target",
                self.target.as_ref().and_then(|t| t.error.as_ref()),
            ),
        ] {
            if let Some(error) = error {
                let _ = writeln!(out, "FAILED {part}: {error}");
            }
        }
        if let Some(run) = &self.self_check {
            if let Some(error) = &run.error {
                let _ = writeln!(out, "FAILED self-check: {error}");
            }
            for check in &run.checks {
                for problem in &check.problems {
                    let _ = writeln!(out, "FAILED self-check: {}: {problem}", check.name);
                }
            }
        }
        out
    }
}

/// Runs `doctor`: fails when a part does not resolve.
pub(crate) fn cmd_doctor(args: &DoctorArgs) -> Result<ExitCode> {
    let report = DoctorReport::resolve(args.target.as_deref());
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", report.render());
    }
    Ok(if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
