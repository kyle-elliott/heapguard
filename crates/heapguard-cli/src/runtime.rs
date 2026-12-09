//! The toolchain, the lint library and the Dylint driver that an analysis runs with.

use crate::args::CommonArgs;
use anyhow::{Context, Result, anyhow, bail};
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

/// The nightly toolchain the analysis runs on: `HEAPGUARD_TOOLCHAIN`, else the toolchain the
/// `heapguard_lint@<toolchain>` library installed next to this executable was built for (the lint
/// only loads into that exact `rustc_driver`), else `nightly`.
pub(crate) fn requested_toolchain() -> String {
    if let Ok(tc) = env::var("HEAPGUARD_TOOLCHAIN") {
        return tc;
    }
    let prefix = lint_lib_prefix();
    let installed = env::current_exe().ok().and_then(|exe| {
        fs::read_dir(exe.parent()?)
            .ok()?
            .flatten()
            .find_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                Some(
                    name.strip_prefix(&prefix)?
                        .strip_suffix(env::consts::DLL_SUFFIX)?
                        .to_owned(),
                )
            })
    });
    installed.unwrap_or_else(|| "nightly".to_owned())
}

pub(crate) fn discover_runtime(common: &CommonArgs) -> Result<RuntimeEnv> {
    let requested = requested_toolchain();
    let rustc_out = Command::new("rustup")
        .args(["which", "rustc", "--toolchain", &requested])
        .output()
        .with_context(|| format!("failed to run `rustup which rustc --toolchain {requested}`"))?;
    if !rustc_out.status.success() {
        bail!("toolchain `{requested}` not found; install it with the `rustc-dev` component");
    }
    let rustc_path = PathBuf::from(String::from_utf8_lossy(&rustc_out.stdout).trim());
    let toolchain_bin = rustc_path
        .parent()
        .ok_or_else(|| anyhow!("could not determine nightly toolchain bin directory"))?
        .to_path_buf();

    let toolchain = toolchain_bin
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("could not determine nightly toolchain name"))?
        .to_owned();

    let driver_path = match &common.driver {
        Some(p) => p.clone(),
        None => find_driver(&toolchain)?,
    };

    let lint_lib_path = match &common.lint_lib {
        Some(p) => p.clone(),
        None => find_lint_library(&toolchain)?,
    };

    Ok(RuntimeEnv {
        toolchain,
        toolchain_bin,
        driver_path,
        lint_lib_path,
    })
}

pub(crate) fn find_lint_library(toolchain: &str) -> Result<PathBuf> {
    if let Some(env_path) = env::var_os("HEAPGUARD_LINT_LIB") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Ok(p);
        }
    }

    let file_name = lint_lib_file_name(toolchain);

    let mut candidates = Vec::new();
    if let Ok(exe) = env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join(&file_name));
        if let Some(parent) = dir.parent() {
            candidates.push(parent.join("release").join(&file_name));
            candidates.push(parent.join("debug").join(&file_name));
        }
    }
    if let Some(ws_root) = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
    {
        candidates.push(ws_root.join("target").join("release").join(&file_name));
        candidates.push(ws_root.join("target").join("debug").join(&file_name));
    }
    if let Ok(cwd) = env::current_dir() {
        candidates.push(cwd.join("target").join("release").join(&file_name));
        candidates.push(cwd.join("target").join("debug").join(&file_name));
    }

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

/// The Dylint driver: the `dylint-driver` built beside this executable (a workspace build of
/// heapguard, whose `heapguard-driver` package builds it for the same toolchain), else the one that
/// `install.ps1`/`install.sh` install in `~/.dylint_drivers/<toolchain>/`.
pub(crate) fn find_driver(toolchain: &str) -> Result<PathBuf> {
    let driver_name = format!("dylint-driver{}", env::consts::EXE_SUFFIX);
    let sibling = env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(&driver_name)));
    if let Some(sibling) = sibling.filter(|p| p.is_file()) {
        return Ok(sibling);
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
