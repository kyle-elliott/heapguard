//! The output of a `cargo check` of the lint: its error output, which goes through this process as
//! it comes, with the colors and the progress bar of a terminal, the errors of its JSON messages,
//! and the causes of a failed build that the pinned toolchain explains, which a scan of both finds:
//! a dependency that enables an unstable feature that the pinned nightly does not have, and a crate
//! whose `rust-version` is newer than it.

use cargo_metadata::semver::Version;
use cargo_metadata::{Metadata, Package, PackageId};
use rustc_hash::FxHashSet;
use std::borrow::Cow;
use std::env;
use std::fmt::Write as _;
use std::io::{self, BufRead, ErrorKind, IsTerminal, Write};
use std::mem;
use std::process::Command;
use terminal_size::{Width, terminal_size_of};

/// The bytes of one line of cargo's output that the scan keeps, after its color codes. The lines
/// that it recognizes are shorter; a longer line (the source line of a diagnostic) is forwarded
/// whole and scanned up to here.
const MAX_SCANNED_LINE_BYTES: usize = 1024;

/// The error codes of a feature that the compiler does not have: an unknown feature (`E0635`), and
/// a `#![feature]` on a compiler that is not a nightly (`E0554`).
const FEATURE_ERROR_CODES: [&str; 2] = ["E0635", "E0554"];

/// Crates whose older releases enable an unstable feature on every nightly, with the first release
/// that builds with the pinned nightly: `proc-macro2` before 1.0.60 enables
/// `proc_macro_span_shrink`, which the compiler no longer has.
const FIXED_RELEASES: [(&str, &str); 1] = [("proc-macro2", "1.0.60")];

/// The text that a JSON message of cargo holds when it reports an error (`"level":"error"`, which
/// also starts the level of an internal compiler error): only such a message is parsed.
const ERROR_LEVEL_JSON: &[u8] = br#""level":"error"#;

/// The failures of a `cargo check` that the pinned toolchain explains, as the scan of its output
/// finds them.
#[derive(Debug, Default)]
pub(crate) struct ToolchainFailures {
    /// The files of the unknown or unstable feature errors, each once, with the code of its first.
    feature_errors: Vec<(&'static str, String)>,
    /// The code of a feature error whose location (`--> <file>:<line>:<column>`) is the next line.
    pending_feature_error: Option<&'static str>,
    /// The version of `rustc` that cargo compared the `rust-version` of each package with.
    rustc_version: Option<String>,
    /// The packages whose `rust-version` is newer than that rustc: `<name>@<version>`, and the
    /// version of rustc that it requires.
    too_new: Vec<(String, String)>,
    /// The next line may name another package of cargo's `rust-version` error.
    in_rust_version_list: bool,
}

impl ToolchainFailures {
    /// Scans one line of cargo's output, without its color codes.
    fn scan_line(&mut self, line: &str) {
        if self.in_rust_version_list {
            if let Some((spec, required)) = line
                .strip_prefix("  ")
                .and_then(|entry| entry.split_once(" requires rustc "))
            {
                self.too_new
                    .push((spec.to_owned(), required.trim_end().to_owned()));
                return;
            }
            self.in_rust_version_list = false;
        }
        if let Some(code) = self.pending_feature_error.take()
            && let Some(location) = line.trim_start().strip_prefix("--> ")
        {
            let file = file_of(location);
            if !self.feature_errors.iter().any(|(_, seen)| seen == file) {
                self.feature_errors.push((code, file.to_owned()));
            }
            return;
        }
        if let Some(rest) = line.strip_prefix("error[") {
            self.pending_feature_error = FEATURE_ERROR_CODES.into_iter().find(|code| {
                rest.strip_prefix(code)
                    .is_some_and(|after| after.starts_with(']'))
            });
        } else if let Some((version, _)) = line
            .strip_prefix("error: rustc ")
            .and_then(|rest| rest.split_once(" is not supported by the following package"))
        {
            self.rustc_version = Some(version.to_owned());
            self.in_rust_version_list = true;
        }
    }

    /// Adds what the scan of another output of the same `cargo check` found.
    pub(crate) fn merge(&mut self, other: Self) {
        self.feature_errors.extend(other.feature_errors);
        self.too_new.extend(other.too_new);
        if self.rustc_version.is_none() {
            self.rustc_version = other.rustc_version;
        }
    }

    /// One explanation per failed package that the pinned `toolchain` explains, with what fixes
    /// it: a dependency outside the workspace with a feature error, and a package with a newer
    /// `rust-version`. Empty when the toolchain explains none.
    pub(crate) fn explain(&self, metadata: &Metadata, toolchain: &str) -> Vec<String> {
        let members: FxHashSet<&PackageId> = metadata.workspace_members.iter().collect();
        let mut explained: FxHashSet<&PackageId> = FxHashSet::default();
        let mut explanations = Vec::new();
        for (code, file) in &self.feature_errors {
            let Some(pkg) = package_of_file(metadata, file) else {
                continue;
            };
            if members.contains(&pkg.id) || !explained.insert(&pkg.id) {
                continue;
            }
            let (name, version) = (pkg.name.as_str(), &pkg.version);
            let mut text = format!(
                "`{name}` {version} enables an unstable feature that the pinned toolchain \
                 `{toolchain}` does not have (error[{code}])"
            );
            if pkg.source.is_some() {
                let _ = write!(
                    text,
                    "; update it: `cargo update -p {name}@{version}`, after raising a version \
                     requirement that pins it with `=`"
                );
                if let Some((_, fixed)) = FIXED_RELEASES
                    .iter()
                    .find(|(crate_name, _)| *crate_name == name)
                {
                    let _ = write!(text, " ({fixed} and later build with this toolchain)");
                }
            }
            explanations.push(text);
        }
        let rustc = self.rustc_version.as_deref().unwrap_or("?");
        for (spec, required) in &self.too_new {
            let pkg = spec.rsplit_once('@').and_then(|(name, version)| {
                let version: Version = version.parse().ok()?;
                metadata
                    .packages
                    .iter()
                    .find(|p| p.name.as_str() == name && p.version == version)
            });
            let mut text = format!(
                "`{spec}` requires rustc {required} (its `rust-version`), newer than rustc \
                 {rustc} of the pinned toolchain `{toolchain}` that HeapGuard analyzes with"
            );
            if let Some(pkg) = pkg
                && pkg.source.is_some()
                && !members.contains(&pkg.id)
            {
                let _ = write!(
                    text,
                    "; select an older release: `cargo update -p {spec} --precise <version>`"
                );
            }
            explanations.push(text);
        }
        explanations
    }
}

/// The file of a location `<file>:<line>:<column>` of a diagnostic.
fn file_of(location: &str) -> &str {
    location.rsplitn(3, ':').nth(2).unwrap_or(location)
}

/// The package of `file`, a file of a diagnostic (relative to the workspace root for the packages
/// in it): the one whose directory is the longest that holds it.
fn package_of_file<'a>(metadata: &'a Metadata, file: &str) -> Option<&'a Package> {
    let path = metadata.workspace_root.as_std_path().join(file);
    metadata
        .packages
        .iter()
        .filter_map(|pkg| Some((pkg, pkg.manifest_path.parent()?.as_std_path())))
        .filter(|(_, dir)| path.starts_with(dir))
        .max_by_key(|(_, dir)| dir.components().count())
        .map(|(pkg, _)| pkg)
}

/// Gives `cmd`, a `cargo check` whose error output goes through this process, the colors and, with
/// `progress`, the progress bar that cargo shows on the terminal that this process writes its
/// errors to: cargo shows neither on a pipe, and draws its bar on one only with a width. A choice
/// of the environment stays, and so do cargo's own reasons for no bar: a dumb terminal and a CI
/// service.
pub(crate) fn keep_terminal_output(cmd: &mut Command, progress: bool) {
    let stderr = io::stderr();
    if !stderr.is_terminal() {
        return;
    }
    if env::var_os("CARGO_TERM_COLOR").is_none() {
        cmd.env("CARGO_TERM_COLOR", "always");
    }
    let no_bar = env::var_os("CARGO_TERM_PROGRESS_WHEN").is_some()
        || env::var_os("TERM").is_some_and(|term| term == "dumb")
        || env::var_os("CI").is_some()
        || env::var_os("TF_BUILD").is_some();
    if progress
        && !no_bar
        && let Some((Width(width), _)) = terminal_size_of(&stderr)
    {
        cmd.env("CARGO_TERM_PROGRESS_WHEN", "always")
            .env("CARGO_TERM_PROGRESS_WIDTH", width.to_string());
    }
}

/// The state of a color code (`ESC [ <parameters> <final byte>`) in [`ScannedLine`].
#[derive(Clone, Copy, Default)]
enum ColorCode {
    /// Not in a color code.
    #[default]
    Outside,
    /// After its `ESC`.
    Escape,
    /// In its parameters, up to its final byte.
    Parameters,
}

/// One line of cargo's output as the scan sees it: without its color codes, and cut at
/// [`MAX_SCANNED_LINE_BYTES`]. A carriage return that does not end the line (`\r\n`) starts it
/// again: cargo draws each frame of its progress bar over the one before, and over it the next
/// line.
#[derive(Default)]
struct ScannedLine {
    bytes: Vec<u8>,
    code: ColorCode,
    /// The last byte was a carriage return.
    carriage_return: bool,
}

impl ScannedLine {
    /// The byte that starts a color code.
    const ESCAPE: u8 = 0x1b;

    /// Adds one byte of the line, which is not its end.
    fn push(&mut self, byte: u8) {
        if byte == b'\r' {
            self.carriage_return = true;
            return;
        }
        if mem::take(&mut self.carriage_return) {
            self.bytes.clear();
        }
        self.code = match (self.code, byte) {
            (ColorCode::Outside, Self::ESCAPE) => ColorCode::Escape,
            (ColorCode::Escape, b'[') => ColorCode::Parameters,
            // The final byte of a code is `@` to `~`.
            (ColorCode::Parameters, b'@'..=b'~') | (ColorCode::Escape, _) => ColorCode::Outside,
            (ColorCode::Parameters, _) => ColorCode::Parameters,
            (ColorCode::Outside, _) => {
                if self.bytes.len() < MAX_SCANNED_LINE_BYTES {
                    self.bytes.push(byte);
                }
                ColorCode::Outside
            }
        };
    }

    /// The text of the line.
    fn text(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.bytes)
    }

    /// Starts the next line.
    fn clear(&mut self) {
        self.bytes.clear();
        self.code = ColorCode::Outside;
        self.carriage_return = false;
    }
}

/// Copies cargo's error output `from` to `to` as it comes, unchanged (a frame of the progress bar
/// as soon as cargo writes it), and scans each line of it, but no frame. A failed write to `to`
/// leaves the rest to the scan, so that cargo never waits on a full pipe.
pub(crate) fn forward_and_scan(
    mut from: impl BufRead,
    mut to: impl Write,
) -> io::Result<ToolchainFailures> {
    let mut failures = ToolchainFailures::default();
    let mut line = ScannedLine::default();
    let mut forwarding = true;
    loop {
        let chunk = match from.fill_buf() {
            Ok([]) => break,
            Ok(chunk) => chunk,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        forwarding = forwarding && to.write_all(chunk).and_then(|()| to.flush()).is_ok();
        for &byte in chunk {
            if byte == b'\n' {
                failures.scan_line(&line.text());
                line.clear();
            } else {
                line.push(byte);
            }
        }
        let read = chunk.len();
        from.consume(read);
    }
    if !line.carriage_return {
        failures.scan_line(&line.text());
    }
    Ok(failures)
}

/// Reads the JSON messages of cargo's output `from`, prints the rendered text of each error to the
/// error output as it comes, and scans it into `failures`. A line holds one message; only a
/// message with an error is parsed.
pub(crate) fn print_errors(
    mut from: impl BufRead,
    failures: &mut ToolchainFailures,
) -> io::Result<()> {
    let mut line = Vec::new();
    while from.read_until(b'\n', &mut line)? > 0 {
        if line
            .windows(ERROR_LEVEL_JSON.len())
            .any(|window| window == ERROR_LEVEL_JSON)
            && let Ok(msg) = serde_json::from_slice::<serde_json::Value>(&line)
        {
            let message = &msg["message"];
            if msg["reason"] == "compiler-message"
                && message["level"]
                    .as_str()
                    .is_some_and(|level| level.starts_with("error"))
                && let Some(rendered) = message["rendered"].as_str()
            {
                eprint!("{rendered}");
                for rendered_line in rendered.lines() {
                    failures.scan_line(rendered_line);
                }
            }
        }
        line.clear();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cargo's error output on a terminal, read a few bytes at a time: the frames of the progress
    /// bar end in a carriage return and the lines that cargo writes over them clear them first.
    /// The output goes on unchanged, and the scan finds the feature error and the `rust-version`
    /// error through the colors, the frames and `\r\n` line ends.
    #[test]
    fn forwards_progress_frames_and_scans_the_lines_between_them() {
        let output = concat!(
            "\x1b[1m\x1b[92m    Checking\x1b[0m proc-macro2 v1.0.51\n",
            "\x1b[1m\x1b[36m    Building\x1b[0m [=====>   ] 2/3: proc-macro2\r",
            "\x1b[K\x1b[1m\x1b[91merror[E0635]\x1b[0m\x1b[1m: unknown feature \
             `proc_macro_span_shrink`\x1b[0m\n",
            "\x1b[0m  \x1b[0m\x1b[0m\x1b[1m\x1b[38;5;12m--> \x1b[0m\x1b[0m\
             /registry/proc-macro2-1.0.51/src/lib.rs:92:30\x1b[0m\n",
            "    Building [=>  ] 0/1: newdep\r",
            "\x1b[K\x1b[1m\x1b[91merror\x1b[0m: rustc 1.102.0-nightly is not supported by the \
             following package:\r\n",
            "  newdep@0.2.0 requires rustc 1.999\r\n",
            "    Building [===>  ] 3/3: app\r",
        );
        let mut forwarded = Vec::new();
        let failures = forward_and_scan(
            io::BufReader::with_capacity(7, output.as_bytes()),
            &mut forwarded,
        )
        .expect("read from memory");
        assert_eq!(String::from_utf8_lossy(&forwarded), output);
        assert_eq!(
            failures.feature_errors,
            [(
                "E0635",
                "/registry/proc-macro2-1.0.51/src/lib.rs".to_owned()
            )]
        );
        assert_eq!(failures.rustc_version.as_deref(), Some("1.102.0-nightly"));
        assert_eq!(
            failures.too_new,
            [("newdep@0.2.0".to_owned(), "1.999".to_owned())]
        );
    }
}
