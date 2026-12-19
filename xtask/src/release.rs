//! `release-prep <version>`: bumps the version of the workspace in every file that names it, turns
//! `## Unreleased` of the CHANGELOG into the section of the release, updates `Cargo.lock`, and
//! checks that the lock file agrees. It refuses a workspace that is at that version already, so a
//! second run changes nothing.

use crate::repo_root;
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use serde::Deserialize;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// The CHANGELOG, relative to the root of the repository.
const CHANGELOG: &str = "CHANGELOG.md";

/// The heading of the section of the CHANGELOG that collects the changes for the next release.
const UNRELEASED: &str = "## Unreleased";

/// Seconds in a day of the calendar of [`civil_date`].
const SECONDS_PER_DAY: u64 = 86_400;

/// A line of a file of the repository that names the version of the workspace.
#[derive(Debug)]
struct VersionSite {
    /// The file, relative to the root of the repository.
    path: &'static str,
    /// The TOML table that holds the line, when the file is TOML.
    table: Option<&'static str>,
    /// The start of the line, after its indentation, up to the version.
    prefix: &'static str,
    /// The text after the version.
    suffix: &'static str,
}

/// Every place that names the version of the workspace, besides `Cargo.lock` and the CHANGELOG.
/// The first is the version of the workspace itself.
const VERSION_SITES: [VersionSite; 4] = [
    VersionSite {
        path: "Cargo.toml",
        table: Some("[workspace.package]"),
        prefix: "version = \"",
        suffix: "\"",
    },
    VersionSite {
        path: ".claude-plugin/plugin.json",
        table: None,
        prefix: "\"version\": \"",
        suffix: "\"",
    },
    VersionSite {
        path: "skills/heapguard/SKILL.md",
        table: None,
        prefix: "cargo heapguard --version     # ",
        suffix: " (",
    },
    VersionSite {
        path: "docs/reference.md",
        table: None,
        prefix: "\"version\": \"",
        suffix: " (",
    },
];

impl VersionSite {
    /// The byte range of the version in `text`, the contents of the file: on the one line that
    /// starts with `prefix` (in `table`) and has `suffix` after it.
    fn find(&self, text: &str) -> Result<Range<usize>> {
        let mut in_table = self.table.is_none();
        let mut found = Vec::new();
        let mut start = 0;
        for line in text.split_inclusive('\n') {
            let line_start = start;
            start += line.len();
            let content = line.trim_start();
            if let Some(table) = self.table
                && content.starts_with('[')
            {
                in_table = content.trim_end() == table;
                continue;
            }
            if !in_table {
                continue;
            }
            let Some(rest) = content.strip_prefix(self.prefix) else {
                continue;
            };
            if let Some(len) = rest.find(self.suffix) {
                let at = line_start + (line.len() - content.len()) + self.prefix.len();
                found.push(at..at + len);
            }
        }
        match found.as_slice() {
            [range] => Ok(range.clone()),
            [] => bail!(
                "{}: no line `{}<version>{}`",
                self.path,
                self.prefix,
                self.suffix
            ),
            _ => bail!(
                "{}: {} lines `{}<version>{}`, not one",
                self.path,
                found.len(),
                self.prefix,
                self.suffix
            ),
        }
    }
}

/// The options of `release-prep`.
#[derive(Args, Debug)]
pub(crate) struct ReleaseArgs {
    /// The version of the release, such as `0.3.1`.
    version: String,
    /// The date of the release section, `YYYY-MM-DD`; today's date in UTC by default.
    #[arg(long)]
    date: Option<String>,
    /// The repository to prepare; this checkout by default.
    #[arg(long)]
    root: Option<PathBuf>,
}

/// Runs `release-prep`: writes the files of [`prepare`], updates the versions of the workspace in
/// `Cargo.lock` with `cargo update --workspace` and checks them.
pub(crate) fn release_prep(args: &ReleaseArgs) -> Result<()> {
    let root = match &args.root {
        Some(root) => root.as_path(),
        None => repo_root(),
    };
    let date = match &args.date {
        Some(date) => date.clone(),
        None => {
            civil_date(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() / SECONDS_PER_DAY)
        }
    };
    let edits = prepare(root, &args.version, &date)?;
    for (path, text) in &edits {
        fs::write(path, text).with_context(|| format!("failed to write `{}`", path.display()))?;
        println!("updated {}", path.display());
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .args(["update", "--workspace"])
        .current_dir(root)
        .env_remove("RUSTUP_TOOLCHAIN")
        .status()
        .context("failed to run `cargo update --workspace`")?;
    ensure!(status.success(), "`cargo update --workspace` failed");
    let lock = fs::read_to_string(root.join("Cargo.lock"))?;
    let stale = stale_lock_packages(&lock, &args.version)?;
    ensure!(
        stale.is_empty(),
        "Cargo.lock still has {} after `cargo update --workspace`",
        stale.join(", ")
    );
    println!("updated Cargo.lock; review the changes and the summary of the release section");
    Ok(())
}

/// The new contents of the files that a release of `version` on `date` changes: every
/// [`VERSION_SITES`] and the CHANGELOG. Fails, before anything is written, when `version` or
/// `date` is malformed, a site is missing or names another version than the workspace, the
/// workspace is at `version` already, or the CHANGELOG has no `## Unreleased` section, an empty one,
/// or a section of `version` already.
fn prepare(root: &Path, version: &str, date: &str) -> Result<Vec<(PathBuf, String)>> {
    ensure!(
        is_version(version),
        "`{version}` is not a version (`1.2.3` or `1.2.3-rc.1`)"
    );
    ensure!(is_date(date), "`{date}` is not a date (`YYYY-MM-DD`)");
    let mut edits = Vec::with_capacity(VERSION_SITES.len() + 1);
    let mut current = String::new();
    for site in &VERSION_SITES {
        let path = root.join(site.path);
        let text = fs::read_to_string(&path)
            .with_context(|| format!("failed to read `{}`", path.display()))?;
        let range = site.find(&text)?;
        let old = &text[range.clone()];
        if current.is_empty() {
            ensure!(old != version, "the workspace is at {version} already");
            old.clone_into(&mut current);
        } else {
            ensure!(
                old == current,
                "{} names version {old}, {} names {current}",
                site.path,
                VERSION_SITES[0].path
            );
        }
        let mut new = String::with_capacity(text.len() + version.len());
        new.push_str(&text[..range.start]);
        new.push_str(version);
        new.push_str(&text[range.end..]);
        edits.push((path, new));
    }
    let path = root.join(CHANGELOG);
    let text = fs::read_to_string(&path)
        .with_context(|| format!("failed to read `{}`", path.display()))?;
    edits.push((path, release_changelog(&text, version, date)?));
    Ok(edits)
}

/// `text`, a CHANGELOG, with its `## Unreleased` heading turned into `## <version> (<date>)`.
fn release_changelog(text: &str, version: &str, date: &str) -> Result<String> {
    let heading = format!("## {version}");
    ensure!(
        !text.lines().any(|line| line
            .strip_prefix(&heading)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))),
        "{CHANGELOG} has a section for {version} already"
    );
    let mut offset = 0;
    let mut unreleased = None;
    for line in text.split_inclusive('\n') {
        if line.trim_end() == UNRELEASED {
            unreleased = Some(offset);
            break;
        }
        offset += line.len();
    }
    let start = unreleased.with_context(|| format!("{CHANGELOG} has no `{UNRELEASED}` section"))?;
    let body = start + UNRELEASED.len();
    let end = text[body..].find("\n## ").map_or(text.len(), |i| body + i);
    ensure!(
        !text[body..end].trim().is_empty(),
        "the `{UNRELEASED}` section of {CHANGELOG} is empty"
    );
    Ok(format!(
        "{}## {version} ({date}){}",
        &text[..start],
        &text[body..]
    ))
}

/// `version` is `MAJOR.MINOR.PATCH`, with an optional pre-release (`-rc.1`).
fn is_version(version: &str) -> bool {
    let (core, pre) = version
        .split_once('-')
        .map_or((version, None), |(core, pre)| (core, Some(pre)));
    let numbers: Vec<&str> = core.split('.').collect();
    numbers.len() == 3
        && numbers
            .iter()
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        && pre.is_none_or(|pre| {
            !pre.is_empty()
                && pre
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        })
}

/// `date` is `YYYY-MM-DD`.
fn is_date(date: &str) -> bool {
    date.len() == 10
        && date.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}

/// The date `days` days after 1970-01-01 in the proleptic Gregorian calendar, `YYYY-MM-DD`: the
/// `civil_from_days` algorithm of Howard Hinnant, over eras of 400 years (146,097 days) that start
/// on March 1st.
fn civil_date(days: u64) -> String {
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The packages of this repository (those without a `source`) in `lock`, a `Cargo.lock`, that are
/// not at `version`, as `name version`.
fn stale_lock_packages(lock: &str, version: &str) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Lock {
        package: Vec<LockPackage>,
    }
    #[derive(Deserialize)]
    struct LockPackage {
        name: String,
        version: String,
        source: Option<String>,
    }
    let lock: Lock = toml::from_str(lock).context("failed to parse Cargo.lock")?;
    Ok(lock
        .package
        .into_iter()
        .filter(|p| p.source.is_none() && p.version != version)
        .map(|p| format!("{} {}", p.name, p.version))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A CHANGELOG with a release section and `unreleased` as the section of the next release.
    fn changelog(unreleased: &str) -> String {
        format!("# Changelog\n\n{unreleased}## 0.0.1 (2026-01-01)\n\n- First.\n")
    }

    /// A copy of the files of this repository that name its version, beside `changelog`.
    fn copy_repository(changelog: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for site in &VERSION_SITES {
            let to = dir.path().join(site.path);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::copy(repo_root().join(site.path), to).unwrap();
        }
        fs::write(dir.path().join(CHANGELOG), changelog).unwrap();
        dir
    }

    #[test]
    fn prepare_bumps_every_site_once() {
        let dir = copy_repository(&changelog("## Unreleased\n\n- A change.\n\n"));
        let root = dir.path();
        for (path, text) in prepare(root, "9.9.9", "2026-12-24").unwrap() {
            fs::write(path, text).unwrap();
        }
        for site in &VERSION_SITES {
            let text = fs::read_to_string(root.join(site.path)).unwrap();
            assert_eq!(&text[site.find(&text).unwrap()], "9.9.9", "{}", site.path);
        }
        assert_eq!(
            fs::read_to_string(root.join(CHANGELOG)).unwrap(),
            changelog("## 9.9.9 (2026-12-24)\n\n- A change.\n\n")
        );
        let again = prepare(root, "9.9.9", "2026-12-24").unwrap_err();
        assert!(
            again.to_string().contains("at 9.9.9 already"),
            "a second run: {again:#}"
        );
    }

    #[test]
    fn prepare_refuses_inconsistent_repositories() {
        let filled = changelog("## Unreleased\n\n- A change.\n\n");
        // (name, CHANGELOG, a file to break, version, date, the start of the error)
        let rows = [
            (
                "no unreleased section",
                changelog(""),
                None,
                "9.9.9",
                "2026-12-24",
                "CHANGELOG.md has no",
            ),
            (
                "empty unreleased section",
                changelog("## Unreleased\n\n"),
                None,
                "9.9.9",
                "2026-12-24",
                "the `## Unreleased` section",
            ),
            (
                "released version",
                changelog("## Unreleased\n\n- A change.\n\n## 9.9.9\n\n"),
                None,
                "9.9.9",
                "2026-12-24",
                "CHANGELOG.md has a section for 9.9.9",
            ),
            (
                "site without a version",
                filled.clone(),
                Some(VERSION_SITES[2].path),
                "9.9.9",
                "2026-12-24",
                "skills/heapguard/SKILL.md: no line",
            ),
            (
                "malformed version",
                filled.clone(),
                None,
                "9.9",
                "2026-12-24",
                "`9.9` is not a version",
            ),
            (
                "malformed date",
                filled,
                None,
                "9.9.9",
                "24.12.2026",
                "`24.12.2026` is not a date",
            ),
        ];
        for (name, changelog, broken, version, date, error) in rows {
            let dir = copy_repository(&changelog);
            if let Some(path) = broken {
                fs::write(dir.path().join(path), "no version here\n").unwrap();
            }
            let err = prepare(dir.path(), version, date).unwrap_err().to_string();
            assert!(err.starts_with(error), "{name}: {err}");
        }
    }

    #[test]
    fn stale_lock_packages_lists_the_packages_of_the_repository() {
        let lock = "version = 4\n\n\
            [[package]]\nname = \"heapguard-cli\"\nversion = \"9.9.9\"\n\n\
            [[package]]\nname = \"xtask\"\nversion = \"0.2.1\"\n\n\
            [[package]]\nname = \"serde\"\nversion = \"1.0.0\"\n\
            source = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
        assert_eq!(stale_lock_packages(lock, "9.9.9").unwrap(), ["xtask 0.2.1"]);
    }

    #[test]
    fn civil_date_counts_leap_years() {
        let rows = [
            ("epoch", 0, "1970-01-01"),
            ("leap day", 11_016, "2000-02-29"),
            ("after a leap day", 11_017, "2000-03-01"),
            ("end of a year", 20_818, "2026-12-31"),
        ];
        for (name, days, date) in rows {
            assert_eq!(civil_date(days), date, "{name}");
        }
    }
}
