//! Fetches the sources of the crates of the corpus with Cargo: a generated package that depends on
//! the crate makes `cargo metadata` download and unpack it into the registry of Cargo, and a copy
//! of it becomes a workspace of its own in the corpus directory, with a lock file and its
//! dependencies downloaded.

use crate::corpus::{CorpusCrate, Layout};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The file that Cargo writes into each package that it unpacks into its registry; not part of
/// the package.
const CARGO_OK_FILE: &str = ".cargo-ok";

/// The Cargo that fetches the crates.
#[derive(Debug)]
pub(crate) struct Cargo {
    /// The program: the Cargo that runs this task (`CARGO`), else `cargo` of `PATH`.
    program: OsString,
    /// The target of the host, the only one whose dependencies the crates download.
    host: String,
}

impl Cargo {
    /// The Cargo that runs this task, and its host.
    pub(crate) fn new() -> Result<Self> {
        let probe = Self {
            program: std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()),
            host: String::new(),
        };
        let out = probe.command().arg("-vV").output()?;
        ensure!(out.status.success(), "`cargo -vV` failed");
        let host = String::from_utf8(out.stdout)?
            .lines()
            .find_map(|line| line.strip_prefix("host: "))
            .context("`cargo -vV` names no host")?
            .to_owned();
        Ok(Self { host, ..probe })
    }

    /// A command of this Cargo. A `RUSTUP_TOOLCHAIN` of the task (mise sets one in some projects,
    /// rustup one for the Cargo that runs the task) would pick the toolchain of the crates; the
    /// callers run it in the directory of the package, so that the Cargo configuration of the
    /// directory of the task does not apply.
    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.env_remove("RUSTUP_TOOLCHAIN");
        cmd
    }

    /// Runs `cmd`, failing with the end of its error output when it fails.
    fn run(mut cmd: Command, what: &str) -> Result<Vec<u8>> {
        let out = cmd
            .output()
            .with_context(|| format!("failed to run `cargo {what}`"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            bail!("`cargo {what}` failed: {}", stderr.trim());
        }
        Ok(out.stdout)
    }
}

/// The part of the output of `cargo metadata` that locates a package.
#[derive(Debug, Deserialize)]
struct Metadata {
    packages: Vec<MetadataPackage>,
}

/// A package of `cargo metadata`.
#[derive(Debug, Deserialize)]
struct MetadataPackage {
    name: String,
    version: String,
    manifest_path: PathBuf,
}

/// Fetches the sources of `krate` into the corpus directory, unless they are there: downloads it
/// with Cargo, copies it out of the registry, makes it a workspace of its own, gives it a lock file
/// when it ships none, and downloads its dependencies for the host.
pub(crate) fn fetch(cargo: &Cargo, layout: &Layout, krate: &CorpusCrate) -> Result<()> {
    let dest = layout.source(krate);
    if dest.exists() {
        return Ok(());
    }
    let id = krate.id();
    let registry_copy = download(cargo, layout, krate)?;
    // A copy beside `dest` that becomes it once complete, so that an interrupted fetch starts over.
    let partial = layout.sources().join(format!(".{id}.partial"));
    if partial.exists() {
        fs::remove_dir_all(&partial)?;
    }
    copy_dir(&registry_copy, &partial)
        .with_context(|| format!("failed to copy `{}`", registry_copy.display()))?;
    let manifest = partial.join("Cargo.toml");
    let mut text = fs::read_to_string(&manifest)?;
    if !text.lines().any(|line| line.trim() == "[workspace]") {
        text.push_str("\n[workspace]\n");
        fs::write(&manifest, text)?;
    }
    if !partial.join("Cargo.lock").exists() {
        let mut cmd = cargo.command();
        cmd.arg("generate-lockfile")
            .arg("--manifest-path")
            .arg(&manifest)
            .current_dir(&partial);
        Cargo::run(cmd, &format!("generate-lockfile` of `{id}"))?;
    }
    let mut cmd = cargo.command();
    cmd.args(["fetch", "--target", &cargo.host, "--manifest-path"])
        .arg(&manifest)
        .current_dir(&partial);
    Cargo::run(cmd, &format!("fetch` of `{id}"))?;
    fs::rename(&partial, &dest)?;
    Ok(())
}

/// Downloads `krate` with a generated package that depends on it alone and returns its directory
/// in the registry of Cargo.
fn download(cargo: &Cargo, layout: &Layout, krate: &CorpusCrate) -> Result<PathBuf> {
    let package = layout.fetch_package(krate);
    fs::create_dir_all(&package)?;
    fs::write(
        package.join("Cargo.toml"),
        format!(
            "[package]\nname = \"corpus-fetch\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\
             publish = false\n\n[lib]\npath = \"lib.rs\"\n\n[dependencies]\n\
             fetched = {{ package = \"{}\", version = \"={}\", default-features = false }}\n\n\
             [workspace]\n",
            krate.name, krate.version
        ),
    )?;
    fs::write(package.join("lib.rs"), "")?;
    let mut cmd = cargo.command();
    cmd.args(["metadata", "--format-version", "1", "--filter-platform"])
        .arg(&cargo.host)
        .arg("--manifest-path")
        .arg(package.join("Cargo.toml"))
        .current_dir(&package);
    let out = Cargo::run(cmd, &format!("metadata` of `{}", krate.id()))?;
    let metadata: Metadata = serde_json::from_slice(&out)?;
    let manifest = metadata
        .packages
        .into_iter()
        .find(|p| p.name == krate.name && p.version == krate.version)
        .map(|p| p.manifest_path)
        .with_context(|| format!("`cargo metadata` does not list `{}`", krate.id()))?;
    fs::remove_dir_all(&package)?;
    manifest
        .parent()
        .map(Path::to_path_buf)
        .context("a manifest path without a directory")
}

/// Copies the directory `from` to `to`, following symbolic links, without the marker of Cargo's
/// registry.
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == CARGO_OK_FILE {
            continue;
        }
        let path = entry.path();
        if fs::metadata(&path)?.is_dir() {
            copy_dir(&path, &to.join(&name))?;
        } else {
            fs::copy(&path, to.join(&name))?;
        }
    }
    Ok(())
}
