//! The toolchain, the lint library and the Dylint driver that an analysis runs with.

use crate::args::CommonArgs;
use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The toolchain and the Dylint parts of an analysis.
pub(crate) struct RuntimeEnv {
    /// The full name of the nightly toolchain.
    pub(crate) toolchain: String,
    /// The `bin` directory of the toolchain.
    pub(crate) toolchain_bin: PathBuf,
    /// The Dylint driver.
    pub(crate) driver_path: PathBuf,
    /// The lint library.
    pub(crate) lint_lib_path: PathBuf,
}

fn lint_lib_prefix() -> String {
    format!("{}heapguard_lint@", env::consts::DLL_PREFIX)
}

fn lint_lib_file_name(toolchain: &str) -> String {
    format!(
        "{}{toolchain}{}",
        lint_lib_prefix(),
        env::consts::DLL_SUFFIX
    )
}

/// Where the name of the toolchain of an analysis comes from ([`requested_toolchain`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ToolchainSource {
    /// `HEAPGUARD_TOOLCHAIN`.
    Env,
    /// The toolchain that the lint library installed beside this executable was built for.
    LintLibrary,
    /// `nightly`, when neither of the others names one.
    Default,
}

/// A toolchain that `rustup` resolved.
pub(crate) struct Toolchain {
    /// The full name, such as `nightly-2026-12-07-x86_64-unknown-linux-gnu`.
    pub(crate) name: String,
    /// The `rustc` of the toolchain.
    pub(crate) rustc: PathBuf,
    /// The `bin` directory of the toolchain.
    pub(crate) bin: PathBuf,
}

/// The nightly toolchain the analysis runs on, and where its name comes from:
/// `HEAPGUARD_TOOLCHAIN`, else the toolchain the `heapguard_lint@<toolchain>` library installed
/// next to this executable was built for (the lint only loads into that exact `rustc_driver`),
/// else `nightly`.
pub(crate) fn requested_toolchain() -> (String, ToolchainSource) {
    if let Ok(tc) = env::var("HEAPGUARD_TOOLCHAIN") {
        return (tc, ToolchainSource::Env);
    }
    let prefix = lint_lib_prefix();
    let installed = env::current_exe().ok().and_then(|exe| {
        let mut toolchains: Vec<(std::time::SystemTime, String)> = fs::read_dir(exe.parent()?)
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let tc = name
                    .strip_prefix(&prefix)?
                    .strip_suffix(env::consts::DLL_SUFFIX)?
                    .to_owned();
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                Some((mtime, tc))
            })
            .collect();
        toolchains.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        toolchains.pop().map(|(_, tc)| tc)
    });
    installed.map_or_else(
        || ("nightly".to_owned(), ToolchainSource::Default),
        |tc| (tc, ToolchainSource::LintLibrary),
    )
}

/// Resolves the toolchain that `requested` names with `rustup which rustc`.
pub(crate) fn resolve_toolchain(requested: &str) -> Result<Toolchain> {
    let rustc_out = Command::new("rustup")
        .args(["which", "rustc", "--toolchain", requested])
        .output()
        .with_context(|| format!("failed to run `rustup which rustc --toolchain {requested}`"))?;
    if !rustc_out.status.success() {
        bail!("toolchain `{requested}` not found; install it with the `rustc-dev` component");
    }
    let rustc = PathBuf::from(String::from_utf8_lossy(&rustc_out.stdout).trim());
    let bin = rustc
        .parent()
        .ok_or_else(|| anyhow!("could not determine nightly toolchain bin directory"))?
        .to_path_buf();

    let name = bin
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("could not determine nightly toolchain name"))?
        .to_owned();

    Ok(Toolchain { name, rustc, bin })
}

pub(crate) fn discover_runtime(common: &CommonArgs) -> Result<RuntimeEnv> {
    let (requested, _) = requested_toolchain();
    let Toolchain { name, bin, .. } = resolve_toolchain(&requested)?;

    let driver_path = match &common.driver {
        Some(p) => p.clone(),
        None => find_driver(&name)?,
    };

    let lint_lib_path = match &common.lint_lib {
        Some(p) => p.clone(),
        None => find_lint_library(&name)?,
    };

    Ok(RuntimeEnv {
        toolchain: name,
        toolchain_bin: bin,
        driver_path,
        lint_lib_path,
    })
}

/// Candidate build/install directories shared by [`find_lint_library`] and [`find_driver`].
fn candidate_build_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = env::current_exe()
        && let Some(dir) = exe.parent()
    {
        dirs.push(dir.to_path_buf());
        if let Some(parent) = dir.parent() {
            dirs.push(parent.join("release"));
            dirs.push(parent.join("debug"));
        }
    }
    if let Some(ws_root) = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
    {
        dirs.push(ws_root.join("target").join("release"));
        dirs.push(ws_root.join("target").join("debug"));
    }
    if let Ok(cwd) = env::current_dir() {
        dirs.push(cwd.join("target").join("release"));
        dirs.push(cwd.join("target").join("debug"));
    }
    dirs
}

pub(crate) fn find_lint_library(toolchain: &str) -> Result<PathBuf> {
    if let Some(env_path) = env::var_os("HEAPGUARD_LINT_LIB") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Ok(p);
        }
    }

    let file_name = lint_lib_file_name(toolchain);
    let candidates: Vec<PathBuf> = candidate_build_dirs()
        .into_iter()
        .map(|d| d.join(&file_name))
        .collect();

    for c in &candidates {
        if c.is_file() {
            return Ok(c.clone());
        }
    }

    bail!(
        "could not find `{file_name}` (searched {}). Build it with `cargo build --release -p heapguard_lint` or pass `--lint-lib <path>`.",
        candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
}

/// The Dylint driver: the `dylint-driver` built beside this executable or in the workspace target
/// directories, else under `$DYLINT_HOME/drivers/<toolchain>/`, else `~/.dylint_drivers/<toolchain>/`.
pub(crate) fn find_driver(toolchain: &str) -> Result<PathBuf> {
    let driver_name = format!("dylint-driver{}", env::consts::EXE_SUFFIX);
    for dir in candidate_build_dirs() {
        let candidate = dir.join(&driver_name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    if let Some(dylint_home) = env::var_os("DYLINT_HOME") {
        let driver_dir = PathBuf::from(dylint_home).join("drivers").join(toolchain);
        let with_exe = driver_dir.join(&driver_name);
        if with_exe.is_file() {
            return Ok(with_exe);
        }
        let plain = driver_dir.join("dylint-driver");
        if plain.is_file() {
            return Ok(plain);
        }
    }
    let home = env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("could not locate user home directory"))?;
    let driver_dir = home.join(".dylint_drivers").join(toolchain);
    let with_exe = driver_dir.join(&driver_name);
    if with_exe.is_file() {
        return Ok(with_exe);
    }
    let installed = driver_dir.join("dylint-driver");
    if !installed.exists() {
        bail!(
            "dylint-driver not found at `{}`. Run `install.ps1` (Windows) or `install.sh` of heapguard, or pass `--driver <path>`.",
            installed.display()
        );
    }
    Ok(installed)
}
