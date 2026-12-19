//! The toolchain, the lint library and the Dylint driver that an analysis runs with.

use crate::args::CommonArgs;
use anyhow::{Context, Result, anyhow, bail};
use heapguard_report::LEGACY_ENV_VARS;
use serde::Serialize;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The extension of a target specification file, which `--target` takes in place of a triple.
const TARGET_SPEC_EXTENSION: &str = "json";

/// The crates that cargo compiles with the lint in the Dylint driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LintedCrates {
    /// The workspace members (`RUSTC_WORKSPACE_WRAPPER`).
    Members,
    /// Every crate, the dependencies included (`RUSTC_WRAPPER`), which write their summaries.
    All,
}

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

impl RuntimeEnv {
    /// The `cargo` of the toolchain, with the environment that runs the lint library in the Dylint
    /// driver for the `linted` crates that it compiles. The toolchain's own cargo and rustc: a
    /// version-manager shim (mise, proxies with a pinned `RUSTUP_TOOLCHAIN`) would otherwise
    /// compile with another toolchain the lint cannot load into. The legacy `HEAPGUARD_*`
    /// variables are cleared, so ambient ones cannot leak into the run.
    pub(crate) fn cargo_with_lint(&self, linted: LintedCrates) -> Result<Command> {
        let mut cmd = Command::new(self.toolchain_bin.join("cargo"));
        // The driver links to the toolchain's `rustc_driver` library: Windows finds it on `PATH`
        // (the toolchain's `bin`), Linux and macOS on the dynamic library path (the toolchain's
        // `lib`).
        let prepend = |var: &str, dir: PathBuf| -> Result<std::ffi::OsString> {
            let cur = env::var_os(var).unwrap_or_default();
            Ok(env::join_paths(
                std::iter::once(dir).chain(env::split_paths(&cur)),
            )?)
        };
        cmd.env("PATH", prepend("PATH", self.toolchain_bin.clone())?);
        let dylib_var = match env::consts::OS {
            "windows" => None,
            "macos" => Some("DYLD_LIBRARY_PATH"),
            _ => Some("LD_LIBRARY_PATH"),
        };
        if let (Some(var), Some(toolchain)) = (dylib_var, self.toolchain_bin.parent()) {
            cmd.env(var, prepend(var, toolchain.join("lib"))?);
        }
        let dylint_libs = serde_json::to_string(&[self.lint_lib_path.to_string_lossy().as_ref()])?;
        // The driver replaces a configured `build.rustc-wrapper` and
        // `build.rustc-workspace-wrapper`, and an empty variable overrides the other: a caching
        // wrapper (sccache) would replay cached outputs without running the lint and writing its
        // reports and summaries.
        let (wrapper, workspace_wrapper) = match linted {
            LintedCrates::Members => (Path::new(""), self.driver_path.as_path()),
            LintedCrates::All => (self.driver_path.as_path(), Path::new("")),
        };
        cmd.env("RUSTC", self.toolchain_bin.join("rustc"))
            .env("RUSTC_WRAPPER", wrapper)
            .env("RUSTC_WORKSPACE_WRAPPER", workspace_wrapper)
            .env("RUSTUP_TOOLCHAIN", &self.toolchain)
            .env("DYLINT_LIBS", dylint_libs);
        for var in LEGACY_ENV_VARS {
            cmd.env_remove(var);
        }
        Ok(cmd)
    }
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

/// The name of the target specification file that `target` names (`specs/my-os.json` names
/// `my-os`), as Cargo names the directory of its build; `None` for a target triple.
pub(crate) fn target_spec_name(target: &str) -> Option<&str> {
    let path = Path::new(target);
    if path.extension()? != TARGET_SPEC_EXTENSION {
        return None;
    }
    path.file_stem()?.to_str()
}

/// The standard library of `target` in the toolchain `name` with its `bin` directory: the
/// directory `<sysroot>/lib/rustlib/<target>/lib` where `rustup target add` installs it. Fails with
/// the command that installs it. `None` for a target specification file, whose standard library
/// Cargo builds itself (`-Zbuild-std`).
pub(crate) fn find_target_std(name: &str, bin: &Path, target: &str) -> Result<Option<PathBuf>> {
    if target_spec_name(target).is_some() {
        return Ok(None);
    }
    let sysroot = bin
        .parent()
        .ok_or_else(|| anyhow!("could not determine the sysroot of `{name}`"))?;
    let dir = sysroot.join("lib").join("rustlib").join(target).join("lib");
    if !dir.is_dir() {
        bail!(
            "the standard library of `{target}` is not installed for the toolchain `{name}`: \
             install it with `rustup target add --toolchain {name} {target}`"
        );
    }
    Ok(Some(dir))
}

pub(crate) fn discover_runtime(common: &CommonArgs) -> Result<RuntimeEnv> {
    let (requested, _) = requested_toolchain();
    let Toolchain { name, bin, .. } = resolve_toolchain(&requested)?;
    if let Some(target) = &common.target {
        find_target_std(&name, &bin, target)?;
    }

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

/// The directories of the parts built with this executable, which [`find_lint_library`] and
/// [`find_driver`] search first: its own directory (where the install scripts put the lint
/// library, and where a build in a target directory has its parts) and the `release` and `debug`
/// directories beside it (the other profile of the same target directory). Neither the workspace
/// this executable was compiled in nor the current directory counts, so an installed executable
/// runs the parts installed for it, wherever it runs and whatever its source checkout holds.
fn candidate_build_dirs() -> Vec<PathBuf> {
    let Some(dir) = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    else {
        return Vec::new();
    };
    let siblings = dir
        .parent()
        .map(|parent| [parent.join("release"), parent.join("debug")]);
    std::iter::once(dir)
        .chain(siblings.into_iter().flatten())
        .collect()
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

/// The Dylint driver: the `dylint-driver` built with this executable ([`candidate_build_dirs`]),
/// else under `$DYLINT_HOME/drivers/<toolchain>/`, else `~/.dylint_drivers/<toolchain>/`.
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
