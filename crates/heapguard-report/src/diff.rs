//! The comparison of two workspace reports: regressions and improvements by function.

use crate::config::SCHEMA_VERSION;
use crate::crate_id::CrateId;
use crate::report::{CrateReport, FunctionReportEntry, WorkspaceReport};
use crate::summary::CrateCounts;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt::{self, Write};
use std::ops::AddAssign;

/// The oldest report schema that [`diff_reports`] reads: 2, that of HeapGuard 0.2. The keys of
/// schema 1 (HeapGuard 0.1) name functions by other paths.
const OLDEST_DIFF_SCHEMA: u32 = 2;

/// The first report schema that holds the conditions of generic functions: 3, that of
/// HeapGuard 0.3. Schema 2 records them as unknowns.
const CONDITIONS_SCHEMA: u32 = 3;

/// Whether a report of schema `schema` records the conditions of its function `entry`. Schema 3
/// lists them. Schema 2 holds the calls through type parameters as unknowns, so a function that
/// it records complete has none, and one that it records incomplete may hide some.
const fn records_conditions(schema: u32, entry: &FunctionReportEntry) -> bool {
    schema >= CONDITIONS_SCHEMA || !entry.effects.incomplete
}

/// Per-crate before/after aggregate counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrateDiff {
    /// The crate; `TOTAL` for the totals.
    pub crate_name: String,
    /// Local functions before.
    pub funcs_before: usize,
    /// Local functions after.
    pub funcs_after: usize,
    /// Functions before that pair with no function after: their changes are not listed.
    pub unpaired_before: usize,
    /// Functions after that pair with no function before: their changes are not listed.
    pub unpaired_after: usize,
    /// Allocation-free functions before.
    pub free_before: usize,
    /// Allocation-free functions after.
    pub free_after: usize,
    /// Functions allocation-free under their conditions before (none in a report of schema 2).
    pub free_if_before: usize,
    /// Functions allocation-free under their conditions after.
    pub free_if_after: usize,
    /// Allocation diagnostics before.
    pub alloc_diags_before: usize,
    /// Allocation diagnostics after.
    pub alloc_diags_after: usize,
    /// Direct and conditional allocation diagnostics before.
    pub direct_cond_before: usize,
    /// Direct and conditional allocation diagnostics after.
    pub direct_cond_after: usize,
    /// Unknown-effect diagnostics before.
    pub unknown_before: usize,
    /// Unknown-effect diagnostics after.
    pub unknown_after: usize,
}

impl CrateDiff {
    /// The row of `crate_name` with its counts `before` and `after` and its `unpaired` functions.
    fn new(
        crate_name: String,
        before: CrateCounts,
        after: CrateCounts,
        unpaired: Unpaired,
    ) -> Self {
        Self {
            crate_name,
            funcs_before: before.funcs,
            funcs_after: after.funcs,
            unpaired_before: unpaired.before,
            unpaired_after: unpaired.after,
            free_before: before.free,
            free_after: after.free,
            free_if_before: before.free_if,
            free_if_after: after.free_if,
            alloc_diags_before: before.diagnostics.allocations(),
            alloc_diags_after: after.diagnostics.allocations(),
            direct_cond_before: before.diagnostics.direct_cond(),
            direct_cond_after: after.diagnostics.direct_cond(),
            unknown_before: before.diagnostics.unknown,
            unknown_after: after.diagnostics.unknown,
        }
    }
}

/// Classification of a per-function allocation change between two reports.
///
/// A function gets one kind per diff: the first variant, in declaration order, that applies. A
/// regression wins over an improvement, and a change of state over a change of the count of sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FunctionDiffKind {
    /// Regression: was proven allocation-free, also under its conditions, now may allocate.
    BecameAllocating,
    /// Regression: had no unknown effect, now has one (`effects.incomplete` turned true).
    BecameUnknown,
    /// Regression: has conditions that it did not have, which its instances must resolve.
    GainedConditions,
    /// Regression: gained allocation sites.
    MoreAllocationSites,
    /// Improvement: was allocating, unknown or allocation-free only under conditions, now proven
    /// allocation-free.
    BecameAllocationFree,
    /// Improvement: had an unknown effect, now has none (`effects.incomplete` turned false), but
    /// may still allocate.
    BecameComplete,
    /// Improvement: lost conditions, and gained none.
    LostConditions,
    /// Improvement: lost allocation sites.
    FewerAllocationSites,
}

impl FunctionDiffKind {
    #[must_use]
    /// The phrase that the diff table shows.
    pub const fn label(self) -> &'static str {
        match self {
            Self::BecameAllocating => "alloc-free -> allocating",
            Self::BecameUnknown => "complete -> unknown",
            Self::GainedConditions => "new conditions",
            Self::MoreAllocationSites => "more alloc sites",
            Self::BecameAllocationFree => "now alloc-free",
            Self::BecameComplete => "unknown -> complete",
            Self::LostConditions => "fewer conditions",
            Self::FewerAllocationSites => "fewer alloc sites",
        }
    }

    /// The frames of the witness that shows `change`, of this kind: of its candidate for a
    /// regression and of its baseline for an improvement; the `unknown_witness` for a change of
    /// completeness, the witness of the first condition that it gained or lost for a change of
    /// conditions, and the `primary_witness` otherwise.
    fn witness(self, change: &FunctionChange<'_>) -> Option<Vec<String>> {
        let side = if self.is_regression() {
            change.after
        } else {
            change.before
        };
        let condition = match self {
            Self::BecameUnknown | Self::BecameComplete => {
                return side.unknown_witness.as_ref().map(|w| w.frames.clone());
            }
            Self::GainedConditions => change.conditions_added.first(),
            Self::LostConditions => change.conditions_removed.first(),
            _ => return side.primary_witness.clone(),
        };
        side.conditions
            .iter()
            .find(|c| Some(&c.text) == condition)
            .map(|c| c.witness.clone())
    }

    /// The change makes the function worse: `--fail-on-regression` fails on it.
    const fn is_regression(self) -> bool {
        matches!(
            self,
            Self::BecameAllocating
                | Self::BecameUnknown
                | Self::GainedConditions
                | Self::MoreAllocationSites
        )
    }

    /// The kind of `change`, or `None` when the function changed in nothing that a diff
    /// reports.
    fn of_change(change: &FunctionChange<'_>) -> Option<Self> {
        let FunctionChange {
            before,
            after,
            sites_before,
            sites_after,
            completeness_recorded: recorded,
            ref conditions_added,
            ref conditions_removed,
        } = *change;
        let (was_free, is_free) = (
            before.is_allocation_free(false),
            after.is_allocation_free(false),
        );
        let (was_incomplete, is_incomplete) = (before.effects.incomplete, after.effects.incomplete);
        if before.is_allocation_free_if_conditions(false)
            && after.effects.may.allocates_or_reallocates()
        {
            Some(Self::BecameAllocating)
        } else if recorded && !was_incomplete && is_incomplete {
            Some(Self::BecameUnknown)
        } else if !conditions_added.is_empty() {
            Some(Self::GainedConditions)
        } else if sites_after > sites_before {
            Some(Self::MoreAllocationSites)
        } else if recorded && !was_free && is_free {
            Some(Self::BecameAllocationFree)
        } else if recorded && was_incomplete && !is_incomplete {
            Some(Self::BecameComplete)
        } else if !conditions_removed.is_empty() {
            Some(Self::LostConditions)
        } else if sites_after < sites_before {
            Some(Self::FewerAllocationSites)
        } else {
            None
        }
    }
}

/// A function of two paired crates and what a diff compares of it.
struct FunctionChange<'a> {
    /// The function in the baseline.
    before: &'a FunctionReportEntry,
    /// The function in the candidate.
    after: &'a FunctionReportEntry,
    /// Its allocation sites in the baseline.
    sites_before: usize,
    /// Its allocation sites in the candidate.
    sites_after: usize,
    /// Neither report records conditions of the function as unknowns
    /// ([`FunctionReportEntry::conditions_not_recorded`]), so its completeness compares.
    completeness_recorded: bool,
    /// The conditions of the candidate that the baseline does not have, by their text; none
    /// unless both reports record the conditions of the function ([`records_conditions`]).
    conditions_added: Vec<String>,
    /// The conditions of the baseline that the candidate does not have.
    conditions_removed: Vec<String>,
}

impl<'a> FunctionChange<'a> {
    /// The change of a function from `before`, in a report of schema `schema_before`, to `after`,
    /// in a report of schema `schema_after`, comparing their conditions where both reports
    /// record them.
    fn new(
        before: &'a FunctionReportEntry,
        after: &'a FunctionReportEntry,
        (sites_before, sites_after): (usize, usize),
        (schema_before, schema_after): (u32, u32),
    ) -> Self {
        let conditions_recorded =
            records_conditions(schema_before, before) && records_conditions(schema_after, after);
        let mut change = Self {
            before,
            after,
            sites_before,
            sites_after,
            completeness_recorded: !before.conditions_not_recorded
                && !after.conditions_not_recorded,
            conditions_added: Vec::new(),
            conditions_removed: Vec::new(),
        };
        if conditions_recorded && (!before.conditions.is_empty() || !after.conditions.is_empty()) {
            let texts = |entry: &'a FunctionReportEntry| {
                let mut texts: Vec<&str> = entry
                    .conditions
                    .iter()
                    .map(|condition| condition.text.as_str())
                    .collect();
                texts.sort_unstable();
                texts.dedup();
                texts
            };
            let (old, new) = (texts(before), texts(after));
            let missing = |from: &[&str], to: &[&str]| -> Vec<String> {
                from.iter()
                    .filter(|text| to.binary_search(text).is_err())
                    .map(|text| (*text).to_owned())
                    .collect()
            };
            change.conditions_added = missing(&new, &old);
            change.conditions_removed = missing(&old, &new);
        }
        change
    }
}

/// What a report says of a function: allocation-free, allocation-free if its conditions are,
/// allocating, or incomplete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FunctionVerdict {
    /// Neither allocates nor reallocates on any path, calls nothing whose effects are unknown and
    /// has no condition (`allocation_free`).
    AllocationFree,
    /// Allocation-free if its conditions neither allocate nor are incomplete: a generic function
    /// whose instances decide.
    AllocationFreeIfConditions,
    /// May allocate or reallocate (`effects.may`), whether or not it also calls something whose
    /// effects are unknown.
    Allocating,
    /// Allocates on no path that the analysis resolves, but calls something whose effects are
    /// unknown (`effects.incomplete`).
    Incomplete,
}

impl FunctionVerdict {
    /// The verdict of the report entry `f`.
    #[must_use]
    pub const fn of(f: &FunctionReportEntry) -> Self {
        if f.is_allocation_free(false) {
            Self::AllocationFree
        } else if f.is_allocation_free_if_conditions(false) {
            Self::AllocationFreeIfConditions
        } else if f.effects.may.allocates_or_reallocates() {
            Self::Allocating
        } else {
            Self::Incomplete
        }
    }

    /// The words that a table shows.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AllocationFree => "allocation-free",
            Self::AllocationFreeIfConditions => "free if conditions",
            Self::Allocating => "allocating",
            Self::Incomplete => "incomplete",
        }
    }
}

/// Per-function regression or improvement entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionDiff {
    /// The crate of the function.
    pub crate_name: String,
    /// The function.
    pub function: String,
    /// How it changed.
    pub kind: FunctionDiffKind,
    /// Allocation sites before.
    pub sites_before: usize,
    /// Allocation sites after.
    pub sites_after: usize,
    /// The witness of the newer report, when it has one.
    pub primary_witness: Option<Vec<String>>,
    /// The conditions that the function has after and did not have before, by their text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions_added: Vec<String>,
    /// The conditions that the function had before and does not have after.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions_removed: Vec<String>,
    /// The verdict of the older report.
    pub verdict_before: FunctionVerdict,
    /// The verdict of the newer report.
    pub verdict_after: FunctionVerdict,
    /// The frames of the witness that shows the change: of the newer report for a regression and
    /// of the older one for an improvement; its `unknown_witness` for `became_unknown` and
    /// `became_complete`, the witness of its first added (removed) condition for
    /// `gained_conditions` (`lost_conditions`), its `primary_witness` for the other kinds.
    pub change_witness: Option<Vec<String>>,
}

/// Complete diff between a baseline and candidate `WorkspaceReport`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportDiff {
    /// The counts of each crate.
    pub crates: Vec<CrateDiff>,
    /// The counts of every crate together.
    pub totals: CrateDiff,
    /// The functions that got worse.
    pub regressions: Vec<FunctionDiff>,
    /// The functions that got better.
    pub improvements: Vec<FunctionDiff>,
}

impl ReportDiff {
    #[must_use]
    /// Some function got worse.
    pub fn has_regressions(&self) -> bool {
        !self.regressions.is_empty()
    }
}

/// A report that [`diff_reports`] does not compare: one of a schema older than 2 (HeapGuard
/// 0.1), or newer than this version of HeapGuard writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnsupportedSchema {
    /// The report is the baseline, not the candidate.
    pub baseline: bool,
    /// The schema of the report or of one of its crates.
    pub schema_version: u32,
}

impl fmt::Display for UnsupportedSchema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let report = if self.baseline {
            "baseline"
        } else {
            "candidate"
        };
        write!(
            f,
            "the {report} report has schema {}, and `diff` reads the schemas {OLDEST_DIFF_SCHEMA} \
             to {SCHEMA_VERSION}: ",
            self.schema_version
        )?;
        if self.schema_version < OLDEST_DIFF_SCHEMA {
            write!(
                f,
                "regenerate it with cargo-heapguard {}",
                env!("CARGO_PKG_VERSION")
            )
        } else {
            f.write_str("compare it with the cargo-heapguard that wrote it")
        }
    }
}

impl std::error::Error for UnsupportedSchema {}

/// The oldest schema of `report` and of its crates, the `baseline` or not; an error when
/// [`diff_reports`] does not read one of them.
fn diff_schema(report: &WorkspaceReport, baseline: bool) -> Result<u32, UnsupportedSchema> {
    let mut oldest = report.schema_version;
    for schema_version in
        std::iter::once(report.schema_version).chain(report.crates.iter().map(|c| c.schema_version))
    {
        if !(OLDEST_DIFF_SCHEMA..=SCHEMA_VERSION).contains(&schema_version) {
            return Err(UnsupportedSchema {
                baseline,
                schema_version,
            });
        }
        oldest = oldest.min(schema_version);
    }
    Ok(oldest)
}

/// The counts of the crates that pair under one identity.
fn crate_counts(crates: &[&CrateReport]) -> CrateCounts {
    let mut counts = CrateCounts::default();
    for c in crates {
        counts += CrateCounts::of(c, false);
    }
    counts
}

/// The allocation diagnostics of each function of `crates`, by its key.
fn diag_counts_by_fn<'a>(crates: &[&'a CrateReport]) -> FxHashMap<&'a str, usize> {
    let mut map: FxHashMap<&'a str, usize> = FxHashMap::default();
    for d in crates.iter().flat_map(|c| &c.diagnostics) {
        if d.diagnostic.category.is_allocation() {
            *map.entry(d.function.as_str()).or_insert(0) += 1;
        }
    }
    map
}

/// The functions of a crate pair that [`pair_functions`] leaves without a partner, by side.
#[derive(Debug, Clone, Copy, Default)]
struct Unpaired {
    before: usize,
    after: usize,
}

impl AddAssign for Unpaired {
    fn add_assign(&mut self, other: Self) {
        self.before += other.before;
        self.after += other.after;
    }
}

/// A function of the baseline crates of a pair, and whether a function of the candidate pairs with
/// it.
struct Baseline<'a> {
    entry: &'a FunctionReportEntry,
    paired: Cell<bool>,
}

/// Pairs the functions of the crates `after` with those of the crates `before` by key. Calls
/// `pair` with each pair, the function of `before` first, and returns the counts of the functions
/// left without a partner.
fn pair_functions<'a>(
    before: &[&'a CrateReport],
    after: &[&'a CrateReport],
    mut pair: impl FnMut(&'a FunctionReportEntry, &'a FunctionReportEntry),
) -> Unpaired {
    let b_fns: FxHashMap<&'a str, Baseline<'a>> = before
        .iter()
        .flat_map(|c| {
            c.functions.iter().map(|entry| {
                let baseline = Baseline {
                    entry,
                    paired: Cell::new(false),
                };
                (entry.key.as_str(), baseline)
            })
        })
        .collect();
    let mut unpaired_after = 0;
    for c in after {
        for af in &c.functions {
            if let Some(b) = b_fns.get(af.key.as_str()) {
                b.paired.set(true);
                pair(b.entry, af);
            } else {
                unpaired_after += 1;
            }
        }
    }
    Unpaired {
        before: before
            .iter()
            .flat_map(|c| &c.functions)
            .filter(|f| !b_fns[f.key.as_str()].paired.get())
            .count(),
        after: unpaired_after,
    }
}

/// The crates of `report` by their identity: one each.
fn crates_by_id(report: &WorkspaceReport) -> FxHashMap<CrateId<'_>, Vec<&CrateReport>> {
    let mut map: FxHashMap<CrateId<'_>, Vec<&CrateReport>> = FxHashMap::default();
    for c in &report.crates {
        map.entry(c.id()).or_default().push(c);
    }
    map
}

/// Compare two `WorkspaceReport`s (`before` baseline vs. `after` candidate), crate by crate. The
/// functions of two paired crates pair by key. Each crate counts the functions that pair with
/// none, and so do those of a crate that only one report holds.
///
/// A baseline of schema 2 (HeapGuard 0.2) holds the calls through type parameters as unknowns:
/// a function that it records complete had no condition, so each condition of the candidate is
/// new; the conditions of a function that it records incomplete do not compare, nor the
/// completeness of one that it records incomplete only through its type parameters
/// ([`FunctionReportEntry::conditions_not_recorded`]).
///
/// # Errors
///
/// When a report, or a crate of one, has a schema older than 2 or newer than this version of
/// HeapGuard writes.
pub fn diff_reports(
    before: &WorkspaceReport,
    after: &WorkspaceReport,
) -> Result<ReportDiff, UnsupportedSchema> {
    let schemas = (diff_schema(before, true)?, diff_schema(after, false)?);
    let before_map = crates_by_id(before);
    let after_map = crates_by_id(after);

    let mut all_keys: BTreeSet<CrateId<'_>> = BTreeSet::new();
    all_keys.extend(before_map.keys().copied());
    all_keys.extend(after_map.keys().copied());

    let mut crates = Vec::with_capacity(all_keys.len());
    let mut total_before = CrateCounts::default();
    let mut total_after = CrateCounts::default();
    let mut total_unpaired = Unpaired::default();
    let mut regressions = Vec::new();
    let mut improvements = Vec::new();

    for &key in &all_keys {
        let b_crs = before_map.get(&key).map_or(&[][..], Vec::as_slice);
        let a_crs = after_map.get(&key).map_or(&[][..], Vec::as_slice);
        let cb = crate_counts(b_crs);
        let ca = crate_counts(a_crs);
        total_before += cb;
        total_after += ca;
        let label = key.label(all_keys.iter().copied());

        let unpaired = if b_crs.is_empty() || a_crs.is_empty() {
            Unpaired {
                before: cb.funcs,
                after: ca.funcs,
            }
        } else {
            let b_sites = diag_counts_by_fn(b_crs);
            let a_sites = diag_counts_by_fn(a_crs);
            pair_functions(b_crs, a_crs, |bf, af| {
                let sites = |by_fn: &FxHashMap<&str, usize>, f: &FunctionReportEntry| {
                    by_fn.get(f.key.as_str()).copied().unwrap_or(0)
                };
                let change = FunctionChange::new(
                    bf,
                    af,
                    (sites(&b_sites, bf), sites(&a_sites, af)),
                    schemas,
                );
                let Some(kind) = FunctionDiffKind::of_change(&change) else {
                    return;
                };
                let entry = FunctionDiff {
                    crate_name: label.clone(),
                    function: af.key.clone(),
                    kind,
                    sites_before: change.sites_before,
                    sites_after: change.sites_after,
                    primary_witness: af.primary_witness.clone(),
                    verdict_before: FunctionVerdict::of(bf),
                    verdict_after: FunctionVerdict::of(af),
                    change_witness: kind.witness(&change),
                    conditions_added: change.conditions_added,
                    conditions_removed: change.conditions_removed,
                };
                if kind.is_regression() {
                    regressions.push(entry);
                } else {
                    improvements.push(entry);
                }
            })
        };
        total_unpaired += unpaired;
        crates.push(CrateDiff::new(label, cb, ca, unpaired));
    }

    regressions.sort_by(|a, b| {
        // `b`'s growth against `a`'s, without signed differences.
        (b.sites_after + a.sites_before)
            .cmp(&(a.sites_after + b.sites_before))
            .then_with(|| a.crate_name.cmp(&b.crate_name))
            .then_with(|| a.function.cmp(&b.function))
    });
    improvements.sort_by(|a, b| {
        (b.sites_before + a.sites_after)
            .cmp(&(a.sites_before + b.sites_after))
            .then_with(|| a.crate_name.cmp(&b.crate_name))
            .then_with(|| a.function.cmp(&b.function))
    });

    Ok(ReportDiff {
        crates,
        totals: CrateDiff::new(
            "TOTAL".to_owned(),
            total_before,
            total_after,
            total_unpaired,
        ),
        regressions,
        improvements,
    })
}

/// Writes the line of the functions of the row `c` that pair with none, when it has any.
fn write_unpaired(out: &mut String, c: &CrateDiff) {
    if c.unpaired_before + c.unpaired_after > 0 {
        let _ = writeln!(
            out,
            "{:<22} {} before, {} after (changes not listed)",
            "  unpaired functions", c.unpaired_before, c.unpaired_after
        );
    }
}

/// Writes the line of the conditions that the function of `d` gained and lost, when it has
/// any: `+` before each gained one, `-` before each lost one.
fn write_conditions(out: &mut String, d: &FunctionDiff) {
    if d.conditions_added.is_empty() && d.conditions_removed.is_empty() {
        return;
    }
    out.push_str("      conditions:");
    let signed = d
        .conditions_added
        .iter()
        .map(|text| ('+', text))
        .chain(d.conditions_removed.iter().map(|text| ('-', text)));
    for (index, (sign, text)) in signed.enumerate() {
        let separator = if index == 0 { " " } else { ", " };
        let _ = write!(out, "{separator}{sign}`{text}`");
    }
    out.push('\n');
}

fn fmt_delta(before: usize, after: usize) -> String {
    match after.cmp(&before) {
        std::cmp::Ordering::Equal => format!("{before} -> {after}"),
        std::cmp::Ordering::Greater => format!("{before} -> {after} (+{})", after - before),
        std::cmp::Ordering::Less => format!("{before} -> {after} (-{})", before - after),
    }
}

/// Writes the row of the counts `c` of the diff table.
fn write_row(out: &mut String, c: &CrateDiff) {
    let _ = writeln!(
        out,
        "{:<22} {:<18} {:<18} {:<20} {:<20} {:<16}",
        c.crate_name,
        fmt_delta(c.free_before, c.free_after),
        fmt_delta(c.free_if_before, c.free_if_after),
        fmt_delta(c.alloc_diags_before, c.alloc_diags_after),
        fmt_delta(c.direct_cond_before, c.direct_cond_after),
        fmt_delta(c.unknown_before, c.unknown_after),
    );
    write_unpaired(out, c);
}

/// Render a human-readable terminal diff table + regressions and improvements.
#[must_use]
pub fn render_diff(diff: &ReportDiff) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "HeapGuard Allocation Diff");
    let _ = writeln!(
        out,
        "============================================================================================================="
    );
    let _ = writeln!(
        out,
        "{:<22} {:<18} {:<18} {:<20} {:<20} {:<16}",
        "Crate", "AllocFree", "FreeIf", "AllocDiags", "Direct+Cond", "Unknown"
    );
    let _ = writeln!(
        out,
        "-------------------------------------------------------------------------------------------------------------"
    );
    for c in &diff.crates {
        write_row(&mut out, c);
    }
    let _ = writeln!(
        out,
        "-------------------------------------------------------------------------------------------------------------"
    );
    write_row(&mut out, &diff.totals);

    if !diff.regressions.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "Regressions ({}):", diff.regressions.len());
        for r in &diff.regressions {
            let _ = writeln!(
                out,
                "  [-] {}::{} [{}] (sites: {} -> {})",
                r.crate_name,
                r.function,
                r.kind.label(),
                r.sites_before,
                r.sites_after
            );
            if let Some(w) = &r.primary_witness
                && !w.is_empty()
            {
                let _ = writeln!(out, "      witness: {}", w.join(" -> "));
            }
            write_conditions(&mut out, r);
        }
    }

    if !diff.improvements.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "Improvements ({}):", diff.improvements.len());
        for imp in diff.improvements.iter().take(25) {
            let _ = writeln!(
                out,
                "  [+] {}::{} [{}] (sites: {} -> {})",
                imp.crate_name,
                imp.function,
                imp.kind.label(),
                imp.sites_before,
                imp.sites_after
            );
            write_conditions(&mut out, imp);
        }
        if diff.improvements.len() > 25 {
            let _ = writeln!(out, "  ... and {} more", diff.improvements.len() - 25);
        }
    }

    out
}

#[cfg(test)]
mod tests;
