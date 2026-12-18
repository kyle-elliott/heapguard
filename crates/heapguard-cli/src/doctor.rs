//! `cargo heapguard doctor`: resolves the toolchain, the lint library and the Dylint driver as an
//! analysis does ([`crate::runtime`]), and reports each part, the failed ones too.

use crate::VERSION;
use crate::args::DoctorArgs;
use crate::runtime::{
    ToolchainSource, find_driver, find_lint_library, requested_toolchain, resolve_toolchain,
};
use anyhow::Result;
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
    /// Resolves each part; a failed one leaves the others to resolve.
    fn resolve() -> Self {
        let (requested, source) = requested_toolchain();
        let toolchain = match resolve_toolchain(&requested) {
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
            ok: toolchain.error.is_none() && lint_library.error.is_none() && driver.error.is_none(),
            version: VERSION,
            toolchain,
            lint_library,
            driver,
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
        if self.ok {
            let _ = writeln!(out, "ok");
        }
        for (part, error) in [
            ("toolchain", &self.toolchain.error),
            ("lint library", &self.lint_library.error),
            ("driver", &self.driver.error),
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
    let report = DoctorReport::resolve();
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
