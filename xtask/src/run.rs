//! `corpus-run`: analyzes the crates of the corpus with one build of HeapGuard and stores the
//! report, the log and the outcome of each crate in the directory of the run. Each analysis builds
//! in a target directory of its own, removed afterwards; `--jobs` analyses run at once, each with
//! at most `--cargo-jobs` compilers, which bounds the memory of the run.

use crate::corpus::{self, CorpusCrate, DEFAULT_JOBS, Layout, parallel};
use crate::fetch::{self, Cargo};
use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// The analysis mode of a run by default: `deep`, as the runs of the corpus that found the
/// regressions of 0.1 and 0.2, which read the MIR of the dependencies.
const DEFAULT_MODE: &str = "deep";

/// The compilers that one analysis runs at once by default (`CARGO_BUILD_JOBS`): with
/// [`DEFAULT_JOBS`] analyses, at most 16 compilers run, and the dependencies of a large crate
/// still build in parallel.
const DEFAULT_CARGO_JOBS: NonZeroUsize = NonZeroUsize::new(4).unwrap();

/// Seconds that the analysis of one crate may take by default before it is stopped: the slowest
/// crate of the corpus takes about a minute under HeapGuard 0.2.1, so this stops only a hung or a
/// runaway analysis.
const DEFAULT_TIMEOUT_SECS: u64 = 2400;

/// How often a worker checks whether its analysis ended, to stop it at its timeout.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// The description of a run in its directory.
pub(crate) const RUN_FILE: &str = "run.json";
/// The outcome of the analysis of a crate, in its directory of the run.
pub(crate) const OUTCOME_FILE: &str = "outcome.json";
/// The JSON report of a crate, in its directory of the run.
pub(crate) const REPORT_FILE: &str = "report.json";
/// The output of the analysis of a crate, in its directory of the run.
const LOG_FILE: &str = "log.txt";

/// The options of `corpus-run`.
#[derive(Args, Debug)]
pub(crate) struct RunArgs {
    /// The corpus directory, outside the repository: the sources of the crates and the runs.
    #[arg(long)]
    dir: PathBuf,
    /// The name of the run, a directory of `<dir>/runs`. A run of that name goes on with the crates
    /// that it has not analyzed.
    label: String,
    /// The `cargo-heapguard` to run; the installed one by default.
    #[arg(long, default_value = "cargo-heapguard")]
    heapguard: PathBuf,
    /// The `--mode` of `cargo heapguard check`.
    #[arg(long, default_value = DEFAULT_MODE)]
    mode: String,
    /// The crates analyzed (and fetched) at once.
    #[arg(long, default_value_t = DEFAULT_JOBS)]
    jobs: NonZeroUsize,
    /// The compilers that each analysis runs at once (`CARGO_BUILD_JOBS`).
    #[arg(long, default_value_t = DEFAULT_CARGO_JOBS)]
    cargo_jobs: NonZeroUsize,
    /// Seconds that the analysis of one crate may take before it is stopped.
    #[arg(long, default_value_t = DEFAULT_TIMEOUT_SECS)]
    timeout: u64,
    /// Analyze only this crate of the corpus (repeatable).
    #[arg(long = "crate", value_name = "NAME")]
    crates: Vec<String>,
    /// More options of `cargo heapguard check`, such as `--lint-lib <file>`. They apply in the
    /// directory of each crate: give paths in them as absolute paths.
    #[arg(last = true)]
    check_args: Vec<String>,
}

/// What a run analyzes with: the same for each crate of the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RunInfo {
    /// The `cargo-heapguard` that ran.
    pub(crate) heapguard: PathBuf,
    /// Its `--version`.
    pub(crate) version: String,
    /// The `--mode` of the analyses.
    pub(crate) mode: String,
    /// The other options of `cargo heapguard check`.
    pub(crate) check_args: Vec<String>,
}

impl RunInfo {
    /// The description of the run in `run_dir`.
    pub(crate) fn load(run_dir: &Path) -> Result<Self> {
        let path = run_dir.join(RUN_FILE);
        let text = fs::read(&path).with_context(|| format!("no run at `{}`", run_dir.display()))?;
        Ok(serde_json::from_slice(&text)?)
    }
}

/// The outcome of the analysis of one crate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CrateRun {
    /// The exit code of `cargo heapguard check`; `None` when a signal ended it.
    pub(crate) exit_code: Option<i32>,
    /// It took longer than `--timeout` and was stopped.
    pub(crate) timed_out: bool,
    /// It wrote its report.
    pub(crate) report: bool,
    /// Milliseconds that it took.
    pub(crate) millis: u64,
}

impl CrateRun {
    /// The outcome in a word or two: `ok`, `exit <code>`, `no report`, `timeout` or `killed`.
    pub(crate) fn status(&self) -> String {
        match self.exit_code {
            _ if self.timed_out => "timeout".to_owned(),
            Some(0) if self.report => "ok".to_owned(),
            Some(0) => "no report".to_owned(),
            Some(code) => format!("exit {code}"),
            None => "killed".to_owned(),
        }
    }
}

/// Runs `corpus-run`: fetches the crates that the corpus directory lacks, then analyzes each crate
/// that the run has not analyzed. Fails when a crate could not be fetched or analyzed (an analysis
/// that fails is an outcome, not an error).
pub(crate) fn run(args: &RunArgs) -> Result<ExitCode> {
    let crates = corpus::crates(&args.crates)?;
    // The analyses and the downloads run in the directories of the crates, so that the Cargo
    // configuration of the directory of the task does not apply to them: the paths that name
    // directories resolve here first.
    fs::create_dir_all(&args.dir)?;
    let layout = Layout::new(&args.dir.canonicalize()?);
    let heapguard = if args.heapguard.components().count() > 1 {
        args.heapguard
            .canonicalize()
            .with_context(|| format!("no `{}`", args.heapguard.display()))?
    } else {
        args.heapguard.clone()
    };
    let run_dir = layout.run(&args.label);
    fs::create_dir_all(&run_dir)?;
    let info = RunInfo {
        version: heapguard_version(&heapguard)?,
        heapguard,
        mode: args.mode.clone(),
        check_args: args.check_args.clone(),
    };
    if run_dir.join(RUN_FILE).exists() {
        let recorded = RunInfo::load(&run_dir)?;
        ensure!(
            recorded == info,
            "the run `{}` analyzed with {recorded:?}, not {info:?}: choose another label",
            args.label
        );
    } else {
        fs::write(run_dir.join(RUN_FILE), serde_json::to_vec_pretty(&info)?)?;
    }
    let todo: Vec<&CorpusCrate> = crates
        .iter()
        .filter(|c| !run_dir.join(c.id()).join(OUTCOME_FILE).exists())
        .collect();
    println!(
        "{}: {} crates to analyze with {} (--mode {})",
        args.label,
        todo.len(),
        info.version,
        info.mode
    );

    let cargo = Cargo::new()?;
    let fetched = parallel(&todo, args.jobs, |c| fetch::fetch(&cargo, &layout, c));
    let mut errors = 0_usize;
    let mut ready = Vec::with_capacity(todo.len());
    for (krate, result) in todo.into_iter().zip(fetched) {
        match result {
            Ok(()) => ready.push(krate),
            Err(err) => {
                errors += 1;
                eprintln!("{}: failed to fetch: {err:#}", krate.id());
            }
        }
    }

    let done = AtomicUsize::new(0);
    let total = ready.len();
    let outcomes = parallel(&ready, args.jobs, |krate| {
        let outcome = analyze(args, &info.heapguard, &layout, &run_dir, krate);
        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
        match &outcome {
            Ok(run) => println!(
                "[{n}/{total}] {} {} {:.1}s",
                krate.id(),
                run.status(),
                Duration::from_millis(run.millis).as_secs_f64()
            ),
            Err(err) => eprintln!("[{n}/{total}] {}: {err:#}", krate.id()),
        }
        outcome
    });
    let (mut analyzed, mut failed) = (0_usize, 0_usize);
    for outcome in &outcomes {
        match outcome {
            Ok(run) => {
                analyzed += 1;
                failed += usize::from(run.status() != "ok");
            }
            Err(_) => errors += 1,
        }
    }
    println!(
        "{}: {analyzed} analyzed ({failed} not ok), {errors} errors; results in `{}`",
        args.label,
        run_dir.display()
    );
    Ok(if errors == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// The `--version` of the `cargo-heapguard` at `heapguard`.
fn heapguard_version(heapguard: &Path) -> Result<String> {
    let out = Command::new(heapguard)
        .args(["heapguard", "--version"])
        .output()
        .with_context(|| format!("failed to run `{}`", heapguard.display()))?;
    ensure!(
        out.status.success(),
        "`{} --version` failed",
        heapguard.display()
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

/// Analyzes `krate` with the `cargo-heapguard` at `heapguard`, in the directory of the crate, and
/// stores its report, log and outcome in its directory of the run.
fn analyze(
    args: &RunArgs,
    heapguard: &Path,
    layout: &Layout,
    run_dir: &Path,
    krate: &CorpusCrate,
) -> Result<CrateRun> {
    let out = run_dir.join(krate.id());
    fs::create_dir_all(&out)?;
    let report = out.join(REPORT_FILE);
    if report.exists() {
        fs::remove_file(&report)?;
    }
    let log = File::create(out.join(LOG_FILE))?;
    let target = layout.target(&args.label, krate);
    let source = layout.source(krate);
    let mut cmd = Command::new(heapguard);
    cmd.args([
        "heapguard",
        "check",
        "--mode",
        &args.mode,
        "--format",
        "json",
    ])
    .arg("--manifest-path")
    .arg(source.join("Cargo.toml"))
    .arg("--target-dir")
    .arg(&target)
    .arg("-o")
    .arg(&report);
    if krate.all_features {
        cmd.arg("--all-features");
    }
    cmd.args(&args.check_args)
        .current_dir(&source)
        .env_remove("RUSTUP_TOOLCHAIN")
        .env("CARGO_BUILD_JOBS", args.cargo_jobs.to_string())
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    let start = Instant::now();
    let deadline = start + Duration::from_secs(args.timeout);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to run `{}`", heapguard.display()))?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            stop(&mut child)?;
            break None;
        }
        thread::sleep(POLL_INTERVAL);
    };
    let run = CrateRun {
        exit_code: status.and_then(|s| s.code()),
        timed_out: status.is_none(),
        report: report.exists(),
        millis: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
    };
    if target.exists() {
        fs::remove_dir_all(&target)
            .with_context(|| format!("failed to remove `{}`", target.display()))?;
    }
    fs::write(out.join(OUTCOME_FILE), serde_json::to_vec_pretty(&run)?)?;
    Ok(run)
}

/// Stops `child` and, on Linux, the processes below it (Cargo and the compilers), which a kill of
/// `child` alone would leave running.
fn stop(child: &mut Child) -> Result<()> {
    if cfg!(target_os = "linux") {
        let mut tree = vec![child.id()];
        let mut i = 0;
        while let Some(&pid) = tree.get(i) {
            tree.extend(children(pid));
            i += 1;
        }
        // A process that ended meanwhile fails its kill, not the others.
        let _ = Command::new("kill")
            .arg("-KILL")
            .args(tree.iter().map(u32::to_string))
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    child.wait()?;
    Ok(())
}

/// The child processes of `pid` that Linux lists in `/proc`; none when it ended.
fn children(pid: u32) -> Vec<u32> {
    let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    tasks
        .filter_map(|task| fs::read_to_string(task.ok()?.path().join("children")).ok())
        .flat_map(|list| {
            list.split_whitespace()
                .filter_map(|p| p.parse().ok())
                .collect::<Vec<u32>>()
        })
        .collect()
}
