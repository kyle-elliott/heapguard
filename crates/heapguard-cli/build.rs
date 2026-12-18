//! Sets `HEAPGUARD_VERSION`, the version that `cargo heapguard --version` and `doctor` print: the
//! package version, followed in a git checkout by the hash and the date of the commit that the
//! build comes from (`0.1.0 (15b2c85a1b2c 2026-12-14)`).

use std::env;
use std::path::Path;
use std::process::Command;

/// The hex digits of the commit hash in the version: enough to name a commit of the repository
/// without ambiguity, as `git log --abbrev=12` does.
const HASH_LEN: usize = 12;

fn main() {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("cargo sets `CARGO_MANIFEST_DIR`");
    let manifest_dir = Path::new(&manifest_dir);
    let package = env::var("CARGO_PKG_VERSION").expect("cargo sets `CARGO_PKG_VERSION`");
    let commit = git(manifest_dir, &["log", "-1", "--format=%H %cs"]).and_then(|line| {
        let (hash, date) = line.split_once(' ')?;
        Some(format!("{} {date}", hash.get(..HASH_LEN)?))
    });
    let version = match commit {
        Some(commit) => format!("{package} ({commit})"),
        None => package,
    };
    println!("cargo::rustc-env=HEAPGUARD_VERSION={version}");

    // A commit moves the ref that `HEAD` names, a checkout rewrites `HEAD`, and `git pack-refs`
    // moves the ref into `packed-refs`. A path that does not exist would rerun the script on every
    // build, so only those that exist are watched; this script is always watched, which keeps the
    // other files of the package from rerunning it.
    println!("cargo::rerun-if-changed=build.rs");
    let head_ref = git(manifest_dir, &["symbolic-ref", "-q", "HEAD"]);
    for name in ["HEAD", "packed-refs"]
        .into_iter()
        .chain(head_ref.as_deref())
    {
        if let Some(path) = git(manifest_dir, &["rev-parse", "--git-path", name]) {
            let path = manifest_dir.join(path);
            if path.exists() {
                println!("cargo::rerun-if-changed={}", path.display());
            }
        }
    }
}

/// The trimmed output of `git <args>` in `dir`, or `None` when git is missing, `dir` is not in a
/// repository or the command fails.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}
