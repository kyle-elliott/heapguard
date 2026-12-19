//! `corpus-compare`: compares two runs of the corpus. For each crate, the outcome of its analysis
//! and the counts of its reports; for each function whose verdict, conditions or allocation sites
//! changed, as `cargo heapguard diff` pairs and classifies it (`heapguard_report::diff_reports`),
//! its verdicts and the witness of the change; and a summary of the changes by verdict and by the
//! end of that witness, which gathers the functions that one model, one unknown call or one
//! condition changed. Prints the summary as tables and writes all of it as JSON.

use crate::corpus::{DEFAULT_JOBS, parallel};
use crate::run::{CrateRun, OUTCOME_FILE, REPORT_FILE, RunInfo};
use anyhow::{Context, Result};
use clap::Args;
use heapguard_report::{
    CrateDiff, FunctionDiff, FunctionDiffKind, FunctionVerdict, WorkspaceReport, diff_reports,
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use std::fmt::{Display, Write as _};
use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

/// The start of the frames of the allocator (`allocator::allocate`), which end the witness of
/// every allocation, so that the frame before them names the allocation.
const ALLOCATOR_FRAME: &str = "allocator::";

/// The classes of changes by witness that the table shows; the JSON holds all of them.
const TABLE_WITNESS_CLASSES: usize = 40;

/// The options of `corpus-compare`.
#[derive(Args, Debug)]
pub(crate) struct CompareArgs {
    /// The corpus directory of the runs.
    #[arg(long)]
    dir: PathBuf,
    /// The earlier run.
    before: String,
    /// The later run.
    after: String,
    /// The JSON file of the comparison; `<dir>/compare-<before>-<after>.json` by default.
    #[arg(short = 'o', long)]
    output: Option<PathBuf>,
    /// The crates compared at once.
    #[arg(long, default_value_t = DEFAULT_JOBS)]
    jobs: NonZeroUsize,
}

/// A run, as the comparison names it.
#[derive(Debug, Serialize)]
struct Run {
    label: String,
    #[serde(flatten)]
    info: RunInfo,
}

/// The comparison of two runs, as `corpus-compare` writes it.
#[derive(Debug, Serialize)]
struct Comparison {
    before: Run,
    after: Run,
    totals: Totals,
    /// Every crate of either run.
    crates: Vec<CrateComparison>,
    /// The changed functions by their verdicts and the kind of the change.
    verdicts: Vec<VerdictChange>,
    /// The changed functions by the kind of the change and the end of its witness.
    witnesses: Vec<WitnessClass>,
    /// Every changed function.
    changes: Vec<FunctionChange>,
}

/// The sums over the crates.
#[derive(Debug, Serialize)]
struct Totals {
    crates: usize,
    /// The crates whose analysis ended otherwise.
    status_changed: usize,
    /// The crates with any change: of status, of counts or of functions.
    changed: usize,
    counts: CrateDiff,
    regressions: usize,
    improvements: usize,
}

/// One crate in both runs.
#[derive(Debug, Serialize)]
struct CrateComparison {
    /// `name-version`.
    #[serde(rename = "crate")]
    id: String,
    /// The outcome of the analysis before ([`CrateRun::status`]), `not run` when the run did not
    /// analyze it.
    status_before: String,
    /// The outcome after.
    status_after: String,
    /// The counts of `cargo heapguard diff` over the crates of its reports, those of a run without
    /// a report being zero.
    counts: CrateDiff,
    regressions: usize,
    improvements: usize,
}

impl CrateComparison {
    /// Its analysis ended otherwise, a count changed, or a function changed.
    fn changed(&self) -> bool {
        let c = &self.counts;
        self.status_before != self.status_after
            || c.funcs_before != c.funcs_after
            || c.free_before != c.free_after
            || c.free_if_before != c.free_if_after
            || c.alloc_diags_before != c.alloc_diags_after
            || c.direct_cond_before != c.direct_cond_after
            || c.unknown_before != c.unknown_after
            || c.unpaired_before + c.unpaired_after > 0
            || self.regressions + self.improvements > 0
    }
}

/// A function that changed: an entry of `regressions` or `improvements` of `cargo heapguard diff`.
#[derive(Debug, Serialize)]
struct FunctionChange {
    /// The crate of the corpus, `name-version`.
    #[serde(rename = "crate")]
    id: String,
    #[serde(flatten)]
    diff: FunctionDiff,
    /// The end of `change_witness` ([`cause`]).
    cause: Option<String>,
}

/// The changed functions with one pair of verdicts and one kind of change.
#[derive(Debug, Serialize)]
struct VerdictChange {
    verdict_before: FunctionVerdict,
    verdict_after: FunctionVerdict,
    kind: FunctionDiffKind,
    functions: usize,
}

/// The changed functions with one kind of change and one end of their witness.
#[derive(Debug, Serialize)]
struct WitnessClass {
    kind: FunctionDiffKind,
    cause: Option<String>,
    functions: usize,
    crates: usize,
    /// The first function of the class: `<crate>: <function>`.
    example: String,
}

/// Runs `corpus-compare`.
pub(crate) fn compare(args: &CompareArgs) -> Result<()> {
    let runs = args.dir.join("runs");
    let (before_dir, after_dir) = (runs.join(&args.before), runs.join(&args.after));
    let before = Run {
        label: args.before.clone(),
        info: RunInfo::load(&before_dir)?,
    };
    let after = Run {
        label: args.after.clone(),
        info: RunInfo::load(&after_dir)?,
    };
    let mut ids = crate_ids(&before_dir)?;
    ids.extend(crate_ids(&after_dir)?);
    let mut ids: Vec<String> = ids.into_iter().collect();
    ids.sort_unstable();
    let compared = parallel(&ids, args.jobs, |id| {
        compare_crate(&before_dir, &after_dir, id)
            .with_context(|| format!("failed to compare `{id}`"))
    });
    let mut crates = Vec::with_capacity(compared.len());
    let mut changes = Vec::new();
    for result in compared {
        let (krate, crate_changes) = result?;
        crates.push(krate);
        changes.extend(crate_changes);
    }
    let comparison = summarize(before, after, crates, changes);
    let output = args.output.clone().unwrap_or_else(|| {
        args.dir
            .join(format!("compare-{}-{}.json", args.before, args.after))
    });
    fs::write(&output, serde_json::to_vec_pretty(&comparison)?)
        .with_context(|| format!("failed to write `{}`", output.display()))?;
    print!("{}", render(&comparison));
    println!("The comparison is in `{}`.", output.display());
    Ok(())
}

/// The crates that the run in `run_dir` analyzed.
fn crate_ids(run_dir: &Path) -> Result<FxHashSet<String>> {
    let mut ids = FxHashSet::default();
    for entry in fs::read_dir(run_dir)? {
        let entry = entry?;
        if entry.path().join(OUTCOME_FILE).exists() {
            ids.insert(entry.file_name().to_string_lossy().into_owned());
        }
    }
    Ok(ids)
}

/// The crate `id` in the runs `before` and `after`, and its functions that changed.
fn compare_crate(
    before: &Path,
    after: &Path,
    id: &str,
) -> Result<(CrateComparison, Vec<FunctionChange>)> {
    let (status_before, report_before) = load_side(before, id)?;
    let (status_after, report_after) = load_side(after, id)?;
    let diff = diff_reports(&report_before, &report_after)?;
    let (regressions, improvements) = (diff.regressions.len(), diff.improvements.len());
    let changes: Vec<FunctionChange> = diff
        .regressions
        .into_iter()
        .chain(diff.improvements)
        .map(|diff| FunctionChange {
            id: id.to_owned(),
            cause: diff.change_witness.as_deref().and_then(cause),
            diff,
        })
        .collect();
    let krate = CrateComparison {
        id: id.to_owned(),
        status_before,
        status_after,
        counts: CrateDiff {
            crate_name: id.to_owned(),
            ..diff.totals
        },
        regressions,
        improvements,
    };
    Ok((krate, changes))
}

/// The status of the crate `id` in the run `run_dir` and its report, empty when it has none.
fn load_side(run_dir: &Path, id: &str) -> Result<(String, WorkspaceReport)> {
    let dir = run_dir.join(id);
    let outcome = dir.join(OUTCOME_FILE);
    if !outcome.exists() {
        return Ok((
            "not run".to_owned(),
            WorkspaceReport::from_crates(Vec::new()),
        ));
    }
    let run: CrateRun = serde_json::from_slice(&fs::read(&outcome)?)?;
    let report = if run.report {
        WorkspaceReport::load_json(&dir.join(REPORT_FILE))?
    } else {
        WorkspaceReport::from_crates(Vec::new())
    };
    Ok((run.status(), report))
}

/// What the witness `frames` leads to: its last frame (an unknown call with its condition, the
/// call of a condition), or, when that is a frame of the allocator, the frame before it with it,
/// which names the allocation (`RawVec::grow_one > allocator::allocate`).
fn cause(frames: &[String]) -> Option<String> {
    let (last, rest) = frames.split_last()?;
    Some(match rest.last() {
        Some(caller) if last.starts_with(ALLOCATOR_FRAME) => format!("{caller} > {last}"),
        _ => last.clone(),
    })
}

/// The comparison of the `crates` of the runs `before` and `after`, whose functions `changes`
/// changed, with its totals and summaries.
fn summarize(
    before: Run,
    after: Run,
    crates: Vec<CrateComparison>,
    changes: Vec<FunctionChange>,
) -> Comparison {
    let mut counts = CrateDiff {
        crate_name: "TOTAL".to_owned(),
        ..CrateDiff::default()
    };
    for c in &crates {
        add_counts(&mut counts, &c.counts);
    }
    let totals = Totals {
        crates: crates.len(),
        status_changed: crates
            .iter()
            .filter(|c| c.status_before != c.status_after)
            .count(),
        changed: crates.iter().filter(|c| c.changed()).count(),
        counts,
        regressions: crates.iter().map(|c| c.regressions).sum(),
        improvements: crates.iter().map(|c| c.improvements).sum(),
    };

    let mut verdicts: FxHashMap<(FunctionVerdict, FunctionVerdict, FunctionDiffKind), usize> =
        FxHashMap::default();
    let mut witnesses: FxHashMap<(FunctionDiffKind, Option<&str>), WitnessGroup<'_>> =
        FxHashMap::default();
    for (i, change) in changes.iter().enumerate() {
        let d = &change.diff;
        *verdicts
            .entry((d.verdict_before, d.verdict_after, d.kind))
            .or_default() += 1;
        let group = witnesses
            .entry((d.kind, change.cause.as_deref()))
            .or_insert_with(|| WitnessGroup {
                crates: FxHashSet::default(),
                functions: 0,
                first: i,
            });
        group.crates.insert(&change.id);
        group.functions += 1;
    }
    let mut verdicts: Vec<VerdictChange> = verdicts
        .into_iter()
        .map(
            |((verdict_before, verdict_after, kind), functions)| VerdictChange {
                verdict_before,
                verdict_after,
                kind,
                functions,
            },
        )
        .collect();
    verdicts.sort_unstable_by(|a, b| {
        b.functions
            .cmp(&a.functions)
            .then_with(|| {
                (a.verdict_before, a.verdict_after).cmp(&(b.verdict_before, b.verdict_after))
            })
            .then_with(|| a.kind.label().cmp(b.kind.label()))
    });
    let mut witnesses: Vec<WitnessClass> = witnesses
        .into_iter()
        .map(|((kind, cause), group)| WitnessClass {
            kind,
            cause: cause.map(str::to_owned),
            functions: group.functions,
            crates: group.crates.len(),
            example: format!(
                "{}: {}",
                changes[group.first].id, changes[group.first].diff.function
            ),
        })
        .collect();
    witnesses.sort_unstable_by(|a, b| {
        b.functions
            .cmp(&a.functions)
            .then_with(|| a.kind.label().cmp(b.kind.label()))
            .then_with(|| a.cause.cmp(&b.cause))
    });
    Comparison {
        before,
        after,
        totals,
        crates,
        verdicts,
        witnesses,
        changes,
    }
}

/// The changed functions of one [`WitnessClass`] while [`summarize`] gathers them.
struct WitnessGroup<'a> {
    crates: FxHashSet<&'a str>,
    functions: usize,
    /// The index of the first function in the changes.
    first: usize,
}

/// Adds the counts of `c` to `total`.
fn add_counts(total: &mut CrateDiff, c: &CrateDiff) {
    // Every field by name, so that a count that `CrateDiff` gains does not compile until it is
    // added here.
    let CrateDiff {
        crate_name: _,
        funcs_before,
        funcs_after,
        unpaired_before,
        unpaired_after,
        free_before,
        free_after,
        free_if_before,
        free_if_after,
        alloc_diags_before,
        alloc_diags_after,
        direct_cond_before,
        direct_cond_after,
        unknown_before,
        unknown_after,
    } = c;
    total.funcs_before += funcs_before;
    total.funcs_after += funcs_after;
    total.unpaired_before += unpaired_before;
    total.unpaired_after += unpaired_after;
    total.free_before += free_before;
    total.free_after += free_after;
    total.free_if_before += free_if_before;
    total.free_if_after += free_if_after;
    total.alloc_diags_before += alloc_diags_before;
    total.alloc_diags_after += alloc_diags_after;
    total.direct_cond_before += direct_cond_before;
    total.direct_cond_after += direct_cond_after;
    total.unknown_before += unknown_before;
    total.unknown_after += unknown_after;
}

/// `before -> after`, or `before` when they are equal.
fn delta<T: PartialEq + Display + ?Sized>(before: &T, after: &T) -> String {
    if before == after {
        before.to_string()
    } else {
        format!("{before} -> {after}")
    }
}

/// The tables of `comparison`: the crates that changed and the totals, the changes by verdict,
/// and the changes by witness.
fn render(comparison: &Comparison) -> String {
    let mut out = String::new();
    let t = &comparison.totals;
    for (side, run) in [("before", &comparison.before), ("after", &comparison.after)] {
        let _ = write!(
            out,
            "{side:<7} {}: {} --mode {}",
            run.label, run.info.version, run.info.mode
        );
        for arg in &run.info.check_args {
            let _ = write!(out, " {arg}");
        }
        out.push('\n');
    }
    let _ = writeln!(
        out,
        "\n{} crates, {} changed, {} with another outcome; {} regressions, {} improvements\n",
        t.crates, t.changed, t.status_changed, t.regressions, t.improvements
    );
    let rows = comparison.crates.iter().filter(|c| c.changed());
    let width = comparison
        .crates
        .iter()
        .map(|c| c.id.len())
        .chain([5])
        .max()
        .unwrap_or(0);
    let _ = writeln!(
        out,
        "{:<width$}  {:<20}  {:<16}  {:<16}  {:<16}  {:<16}  {:<16}  {:>6}  {:>6}",
        "Crate",
        "Outcome",
        "Functions",
        "AllocFree",
        "FreeIf",
        "AllocDiags",
        "Unknown",
        "Regr",
        "Impr"
    );
    let mut row = |id: &str, status: String, c: &CrateDiff, regr: usize, impr: usize| {
        let _ = writeln!(
            out,
            "{id:<width$}  {status:<20}  {:<16}  {:<16}  {:<16}  {:<16}  {:<16}  {regr:>6}  \
             {impr:>6}",
            delta(&c.funcs_before, &c.funcs_after),
            delta(&c.free_before, &c.free_after),
            delta(&c.free_if_before, &c.free_if_after),
            delta(&c.alloc_diags_before, &c.alloc_diags_after),
            delta(&c.unknown_before, &c.unknown_after),
        );
    };
    for c in rows {
        row(
            &c.id,
            delta(c.status_before.as_str(), c.status_after.as_str()),
            &c.counts,
            c.regressions,
            c.improvements,
        );
    }
    row(
        "TOTAL",
        String::new(),
        &t.counts,
        t.regressions,
        t.improvements,
    );
    if comparison.changes.is_empty() {
        let _ = writeln!(out, "\nNo function changed.");
        return out;
    }

    let _ = writeln!(
        out,
        "\nBy verdict\n{:<18}  {:<18}  {:<26}  {:>9}",
        "Before", "After", "Kind", "Functions"
    );
    for v in &comparison.verdicts {
        let _ = writeln!(
            out,
            "{:<18}  {:<18}  {:<26}  {:>9}",
            v.verdict_before.label(),
            v.verdict_after.label(),
            v.kind.label(),
            v.functions
        );
    }

    let _ = writeln!(
        out,
        "\nBy witness\n{:<26}  {:>9}  {:>6}  Witness ends at / first function",
        "Kind", "Functions", "Crates"
    );
    for w in comparison.witnesses.iter().take(TABLE_WITNESS_CLASSES) {
        let _ = writeln!(
            out,
            "{:<26}  {:>9}  {:>6}  {}\n{:<45}  {}",
            w.kind.label(),
            w.functions,
            w.crates,
            w.cause.as_deref().unwrap_or("(no witness)"),
            "",
            w.example
        );
    }
    let more = comparison
        .witnesses
        .len()
        .saturating_sub(TABLE_WITNESS_CLASSES);
    if more > 0 {
        let _ = writeln!(out, "... {more} more in the JSON");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use heapguard_report::SCHEMA_VERSION;
    use serde_json::{Value, json};

    /// A function of a report: allocation-free without a witness, else allocating at the end of
    /// `witness` or, when that is an unknown call, incomplete.
    fn function(key: &str, witness: &[&str]) -> Value {
        let unknown = witness
            .last()
            .is_some_and(|f| !f.starts_with(ALLOCATOR_FRAME));
        let may = if witness.is_empty() || unknown {
            ""
        } else {
            "ALLOCATE"
        };
        json!({
            "key": key,
            "is_local": true,
            "effects": {"may": may, "must": "", "incomplete": unknown},
            "extended_effects": "",
            "allocation_free": witness.is_empty(),
            "hot_allocation_free": witness.is_empty(),
            "asserted_alloc_free": false,
            "primary_witness": (!witness.is_empty()).then_some(witness),
            "primary_witness_locations": null,
            "unknown_witness": unknown.then(|| json!({
                "frames": witness,
                "locations": vec![Value::Null; witness.len()],
                "condition": "unresolved dynamic dispatch",
            })),
        })
    }

    /// A generic function that is allocation-free if its one condition, the call `condition`, is.
    fn generic(key: &str, condition: &str) -> Value {
        let mut f = function(key, &[]);
        f["allocation_free"] = false.into();
        f["hot_allocation_free"] = false.into();
        f["conditions"] = json!([{
            "text": condition,
            "on": "T",
            "witness": [key, condition],
            "locations": [null, null],
            "cold": false,
        }]);
        f
    }

    /// Writes the outcome `exit_code` of the crate `id` into the run `run_dir`, with a report of
    /// `functions` when it has some.
    fn write_crate(run_dir: &Path, id: &str, exit_code: i32, functions: Option<&[Value]>) {
        let dir = run_dir.join(id);
        fs::create_dir_all(&dir).unwrap();
        if let Some(functions) = functions {
            let report = json!({"schema_version": SCHEMA_VERSION, "crates": [{
                "schema_version": SCHEMA_VERSION,
                "crate_name": "demo",
                "package": "demo",
                "target_kind": "lib",
                "is_bin": false,
                "functions": functions,
                "diagnostics": [],
            }]});
            fs::write(dir.join(REPORT_FILE), report.to_string()).unwrap();
        }
        let outcome = CrateRun {
            exit_code: Some(exit_code),
            timed_out: false,
            report: functions.is_some(),
            millis: 1,
        };
        fs::write(
            dir.join(OUTCOME_FILE),
            serde_json::to_vec(&outcome).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn cause_names_the_allocation_or_the_unknown_call() {
        let rows: [(&str, &[&str], Option<&str>); 4] = [
            (
                "allocation",
                &["f", "Vec::push", "RawVec::grow_one", "allocator::allocate"],
                Some("RawVec::grow_one > allocator::allocate"),
            ),
            (
                "unknown call",
                &["f", "g", "fn_ptr (unresolved function pointer)"],
                Some("fn_ptr (unresolved function pointer)"),
            ),
            (
                "allocator alone",
                &["allocator::allocate"],
                Some("allocator::allocate"),
            ),
            ("no frame", &[], None),
        ];
        for (name, frames, expected) in rows {
            let frames: Vec<String> = frames.iter().map(|&f| f.to_owned()).collect();
            assert_eq!(cause(&frames).as_deref(), expected, "{name}");
        }
    }

    #[test]
    fn compare_crate_pairs_functions_and_keeps_outcomes() {
        let runs = tempfile::tempdir().unwrap();
        let (before, after) = (runs.path().join("before"), runs.path().join("after"));
        let grow = ["f", "Vec::push", "RawVec::grow_one", "allocator::allocate"];
        let dispatch = ["g", "dyn Sink::put (unresolved dynamic dispatch)"];
        let clone = "<T as std::clone::Clone>::clone";
        write_crate(
            &before,
            "same-1.0.0",
            0,
            Some(&[function("f", &grow), function("g", &[])]),
        );
        write_crate(
            &after,
            "same-1.0.0",
            0,
            Some(&[function("f", &grow), function("g", &[])]),
        );
        write_crate(
            &before,
            "changed-1.0.0",
            0,
            Some(&[function("f", &[]), function("g", &[]), function("h", &[])]),
        );
        write_crate(
            &after,
            "changed-1.0.0",
            0,
            Some(&[
                function("f", &grow),
                function("g", &dispatch),
                generic("h", clone),
            ]),
        );
        write_crate(&before, "broken-1.0.0", 0, Some(&[function("f", &[])]));
        write_crate(&after, "broken-1.0.0", 101, None);

        let (same, same_changes) = compare_crate(&before, &after, "same-1.0.0").unwrap();
        assert!(!same.changed() && same_changes.is_empty(), "same: {same:?}");

        let (grown, grown_changes) = compare_crate(&before, &after, "changed-1.0.0").unwrap();
        assert_eq!((grown.regressions, grown.improvements), (3, 0));
        assert_eq!(
            (grown.counts.free_after, grown.counts.free_if_after),
            (0, 1)
        );
        let changes: Vec<_> = grown_changes
            .iter()
            .map(|c| {
                (
                    c.id.as_str(),
                    c.diff.function.as_str(),
                    c.diff.verdict_before,
                    c.diff.verdict_after,
                    c.cause.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            changes,
            [
                (
                    "changed-1.0.0",
                    "f",
                    FunctionVerdict::AllocationFree,
                    FunctionVerdict::Allocating,
                    Some("RawVec::grow_one > allocator::allocate"),
                ),
                (
                    "changed-1.0.0",
                    "g",
                    FunctionVerdict::AllocationFree,
                    FunctionVerdict::Incomplete,
                    Some("dyn Sink::put (unresolved dynamic dispatch)"),
                ),
                (
                    "changed-1.0.0",
                    "h",
                    FunctionVerdict::AllocationFree,
                    FunctionVerdict::AllocationFreeIfConditions,
                    Some(clone),
                ),
            ]
        );

        // A failed analysis keeps its outcome and counts no function; its functions change in
        // nothing that a verdict shows.
        let (broken, broken_changes) = compare_crate(&before, &after, "broken-1.0.0").unwrap();
        assert_eq!(
            (broken.status_before.as_str(), broken.status_after.as_str()),
            ("ok", "exit 101")
        );
        assert_eq!(
            (broken.counts.funcs_before, broken.counts.funcs_after),
            (1, 0)
        );
        assert!(broken.changed() && broken_changes.is_empty());
    }

    #[test]
    fn summarize_groups_changes_by_verdict_and_witness() {
        let run = |label: &str| Run {
            label: label.to_owned(),
            info: RunInfo {
                heapguard: PathBuf::from("cargo-heapguard"),
                version: "0.0.0".to_owned(),
                mode: "deep".to_owned(),
                check_args: Vec::new(),
            },
        };
        let change = |id: &str, function: &str, kind, cause: &str| FunctionChange {
            id: id.to_owned(),
            diff: FunctionDiff {
                crate_name: "demo".to_owned(),
                function: function.to_owned(),
                kind,
                sites_before: 0,
                sites_after: 1,
                primary_witness: None,
                conditions_added: Vec::new(),
                conditions_removed: Vec::new(),
                verdict_before: FunctionVerdict::AllocationFree,
                verdict_after: FunctionVerdict::Allocating,
                change_witness: None,
            },
            cause: Some(cause.to_owned()),
        };
        let grow = "RawVec::grow_one > allocator::allocate";
        let changes = vec![
            change("a-1.0.0", "f", FunctionDiffKind::BecameAllocating, grow),
            change(
                "b-1.0.0",
                "g",
                FunctionDiffKind::BecameAllocating,
                "Box::new",
            ),
            change("b-1.0.0", "h", FunctionDiffKind::BecameAllocating, grow),
            change("b-1.0.0", "i", FunctionDiffKind::BecameAllocating, grow),
        ];
        let comparison = summarize(run("before"), run("after"), Vec::new(), changes);
        let witnesses: Vec<_> = comparison
            .witnesses
            .iter()
            .map(|w| {
                (
                    w.cause.as_deref(),
                    w.functions,
                    w.crates,
                    w.example.as_str(),
                )
            })
            .collect();
        assert_eq!(
            witnesses,
            [
                (Some(grow), 3, 2, "a-1.0.0: f"),
                (Some("Box::new"), 1, 1, "b-1.0.0: g"),
            ]
        );
        let verdicts: Vec<_> = comparison.verdicts.iter().map(|v| v.functions).collect();
        assert_eq!(verdicts, [4]);
    }
}
