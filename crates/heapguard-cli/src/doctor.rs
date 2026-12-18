//! `cargo heapguard doctor`: resolves the toolchain, the lint library and the Dylint driver as an
//! analysis does ([`crate::runtime`]), and the standard library of a `--target`, and reports each
//! part, the failed ones too.

use crate::VERSION;
use crate::args::DoctorArgs;
use crate::runtime::{
    ToolchainSource, find_driver, find_lint_library, find_target_std, requested_toolchain,
    resolve_toolchain,
};
use anyhow::{Result, anyhow};
use serde::Serialize;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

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
        Self {
            ok: toolchain.error.is_none()
                && lint_library.error.is_none()
                && driver.error.is_none()
                && target.as_ref().is_none_or(|t| t.error.is_none()),
            version: VERSION,
            toolchain,
            lint_library,
            driver,
            target,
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
