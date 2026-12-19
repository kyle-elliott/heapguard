//! The repository tasks of HeapGuard, which `mise.toml` runs: the corpus regression check
//! (`corpus-run`, `corpus-compare`), which analyzes a pinned list of crates of crates.io with a
//! build of HeapGuard and compares two such runs, and the preparation of a release
//! (`release-prep`).

mod compare;
mod corpus;
mod fetch;
mod release;
mod run;

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::Path;
use std::process::ExitCode;

/// The repository tasks of HeapGuard.
#[derive(Parser, Debug)]
#[command(name = "xtask")]
struct Cli {
    #[command(subcommand)]
    command: Task,
}

#[derive(Subcommand, Debug)]
enum Task {
    /// Analyze the crates of the corpus (`xtask/corpus.toml`) with a build of HeapGuard.
    CorpusRun(run::RunArgs),
    /// Compare two runs of the corpus: the outcome and the counts of each crate, and each function
    /// whose verdict changed.
    CorpusCompare(compare::CompareArgs),
    /// Bump the version of the workspace and turn `## Unreleased` of the CHANGELOG into the section
    /// of the release.
    ReleasePrep(release::ReleaseArgs),
}

/// The root of the repository that this task was built from.
fn repo_root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."))
}

fn main() -> ExitCode {
    let result: Result<ExitCode> = match Cli::parse().command {
        Task::CorpusRun(args) => run::run(&args),
        Task::CorpusCompare(args) => compare::compare(&args).map(|()| ExitCode::SUCCESS),
        Task::ReleasePrep(args) => release::release_prep(&args).map(|()| ExitCode::SUCCESS),
    };
    result.unwrap_or_else(|err| {
        eprintln!("xtask error: {err:#}");
        ExitCode::FAILURE
    })
}
