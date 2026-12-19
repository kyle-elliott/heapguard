//! The comparison of two workspace reports: regressions and improvements by function.

use crate::crate_id::{CrateId, TargetKind};
use crate::report::{CrateReport, FunctionReportEntry, WorkspaceReport};
use crate::summary::CrateCounts;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::Write;

/// Per-crate before/after aggregate counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrateDiff {
    /// The crate; `TOTAL` for the totals.
    pub crate_name: String,
    /// Local functions before.
    pub funcs_before: usize,
    /// Local functions after.
    pub funcs_after: usize,
    /// Allocation-free functions before.
    pub free_before: usize,
    /// Allocation-free functions after.
    pub free_after: usize,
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
    /// The row of `crate_name` with its counts `before` and `after`.
    fn new(crate_name: String, before: CrateCounts, after: CrateCounts) -> Self {
        Self {
            crate_name,
            funcs_before: before.funcs,
            funcs_after: after.funcs,
            free_before: before.free,
            free_after: after.free,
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
    /// Regression: was proven allocation-free, now may allocate.
    BecameAllocating,
    /// Regression: had no unknown effect, now has one (`effects.incomplete` turned true).
    BecameUnknown,
    /// Regression: gained allocation sites.
    MoreAllocationSites,
    /// Improvement: was allocating or unknown, now proven allocation-free.
    BecameAllocationFree,
    /// Improvement: had an unknown effect, now has none (`effects.incomplete` turned false), but
    /// may still allocate.
    BecameComplete,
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
            Self::MoreAllocationSites => "more alloc sites",
            Self::BecameAllocationFree => "now alloc-free",
            Self::BecameComplete => "unknown -> complete",
            Self::FewerAllocationSites => "fewer alloc sites",
        }
    }

    /// The change makes the function worse: `--fail-on-regression` fails on it.
    const fn is_regression(self) -> bool {
        matches!(
            self,
            Self::BecameAllocating | Self::BecameUnknown | Self::MoreAllocationSites
        )
    }

    /// The kind of the change of a function from `before` to `after`, with `sites_before` and
    /// `sites_after` allocation sites, or `None` when it changed in nothing that a diff reports.
    fn of_change(
        before: &FunctionReportEntry,
        after: &FunctionReportEntry,
        sites_before: usize,
        sites_after: usize,
    ) -> Option<Self> {
        let (was_free, is_free) = (
            before.is_allocation_free(false),
            after.is_allocation_free(false),
        );
        let (was_incomplete, is_incomplete) = (before.effects.incomplete, after.effects.incomplete);
        if was_free && after.effects.may.allocates_or_reallocates() {
            Some(Self::BecameAllocating)
        } else if !was_incomplete && is_incomplete {
            Some(Self::BecameUnknown)
        } else if sites_after > sites_before {
            Some(Self::MoreAllocationSites)
        } else if !was_free && is_free {
            Some(Self::BecameAllocationFree)
        } else if was_incomplete && !is_incomplete {
            Some(Self::BecameComplete)
        } else if sites_after < sites_before {
            Some(Self::FewerAllocationSites)
        } else {
            None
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

/// The counts of the crates that pair under one identity.
fn crate_counts(crates: &[&CrateReport]) -> CrateCounts {
    let mut counts = CrateCounts::default();
    for c in crates {
        counts += CrateCounts::of(c, false);
    }
    counts
}

/// The allocation diagnostics of each function of `crates`, by its name.
fn diag_counts_by_fn<'a>(crates: &[&'a CrateReport]) -> FxHashMap<&'a str, usize> {
    let mut map: FxHashMap<&'a str, usize> = FxHashMap::default();
    for d in crates.iter().flat_map(|c| &c.diagnostics) {
        if d.diagnostic.category.is_allocation() {
            *map.entry(d.function.as_str()).or_insert(0) += 1;
        }
    }
    map
}

fn fn_lookup_key(f: &FunctionReportEntry) -> &str {
    if f.key.is_empty() {
        f.display_name.as_str()
    } else {
        f.key.as_str()
    }
}

/// The identity under which [`diff_reports`] pairs the crate `c` with its counterpart: its own,
/// or, when one of the two reports comes from HeapGuard 0.1.3 or earlier (`legacy`), its crate
/// name and whether it is a binary, which is all that such a report holds.
fn diff_id(c: &CrateReport, legacy: bool) -> CrateId<'_> {
    if legacy {
        CrateId {
            crate_name: &c.crate_name,
            package: "",
            target_kind: if c.is_bin {
                TargetKind::Bin
            } else {
                TargetKind::Lib
            },
        }
    } else {
        c.id()
    }
}

/// The crates of `report` by the identity under which [`diff_reports`] pairs them ([`diff_id`]):
/// one each, except that against a report of 0.1.3 or earlier the crates of one name in several
/// packages (two members with one `[lib] name`) pair together.
fn crates_by_id(
    report: &WorkspaceReport,
    legacy: bool,
) -> FxHashMap<CrateId<'_>, Vec<&CrateReport>> {
    let mut map: FxHashMap<CrateId<'_>, Vec<&CrateReport>> = FxHashMap::default();
    for c in &report.crates {
        map.entry(diff_id(c, legacy)).or_default().push(c);
    }
    map
}

/// Compare two `WorkspaceReport`s (`before` baseline vs. `after` candidate), crate by crate. When
/// one of them comes from HeapGuard 0.1.3 or earlier, whose reports name no package, the crates
/// pair by crate name and whether they are binaries.
#[must_use]
pub fn diff_reports(before: &WorkspaceReport, after: &WorkspaceReport) -> ReportDiff {
    let legacy = before
        .crates
        .iter()
        .chain(&after.crates)
        .any(|c| c.package.is_empty());
    let before_map = crates_by_id(before, legacy);
    let after_map = crates_by_id(after, legacy);

    let mut all_keys: BTreeSet<CrateId<'_>> = BTreeSet::new();
    all_keys.extend(before_map.keys().copied());
    all_keys.extend(after_map.keys().copied());

    let mut crates = Vec::with_capacity(all_keys.len());
    let mut total_before = CrateCounts::default();
    let mut total_after = CrateCounts::default();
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
        crates.push(CrateDiff::new(label.clone(), cb, ca));

        if !b_crs.is_empty() && !a_crs.is_empty() {
            let b_fns: FxHashMap<&str, &FunctionReportEntry> = b_crs
                .iter()
                .flat_map(|c| &c.functions)
                .map(|f| (fn_lookup_key(f), f))
                .collect();
            let b_sites = diag_counts_by_fn(b_crs);
            let a_sites = diag_counts_by_fn(a_crs);

            for af in a_crs.iter().flat_map(|c| &c.functions) {
                let Some(bf) = b_fns.get(fn_lookup_key(af)).copied() else {
                    continue;
                };
                let fn_name = af.display_name.as_str();
                let sb = b_sites.get(fn_name).copied().unwrap_or(0);
                let sa = a_sites.get(fn_name).copied().unwrap_or(0);
                let Some(kind) = FunctionDiffKind::of_change(bf, af, sb, sa) else {
                    continue;
                };
                let entry = FunctionDiff {
                    crate_name: label.clone(),
                    function: af.display_name.clone(),
                    kind,
                    sites_before: sb,
                    sites_after: sa,
                    primary_witness: af.primary_witness.clone(),
                };
                if kind.is_regression() {
                    regressions.push(entry);
                } else {
                    improvements.push(entry);
                }
            }
        }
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

    ReportDiff {
        crates,
        totals: CrateDiff::new("TOTAL".to_owned(), total_before, total_after),
        regressions,
        improvements,
    }
}

fn fmt_delta(before: usize, after: usize) -> String {
    match after.cmp(&before) {
        std::cmp::Ordering::Equal => format!("{before} -> {after}"),
        std::cmp::Ordering::Greater => format!("{before} -> {after} (+{})", after - before),
        std::cmp::Ordering::Less => format!("{before} -> {after} (-{})", before - after),
    }
}

/// Render a human-readable terminal diff table + regressions and improvements.
#[must_use]
pub fn render_diff(diff: &ReportDiff) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "HeapGuard Allocation Diff");
    let _ = writeln!(
        out,
        "=========================================================================================="
    );
    let _ = writeln!(
        out,
        "{:<22} {:<18} {:<20} {:<20} {:<16}",
        "Crate", "AllocFree", "AllocDiags", "Direct+Cond", "Unknown"
    );
    let _ = writeln!(
        out,
        "------------------------------------------------------------------------------------------"
    );
    for c in &diff.crates {
        let _ = writeln!(
            out,
            "{:<22} {:<18} {:<20} {:<20} {:<16}",
            c.crate_name,
            fmt_delta(c.free_before, c.free_after),
            fmt_delta(c.alloc_diags_before, c.alloc_diags_after),
            fmt_delta(c.direct_cond_before, c.direct_cond_after),
            fmt_delta(c.unknown_before, c.unknown_after),
        );
    }
    let _ = writeln!(
        out,
        "------------------------------------------------------------------------------------------"
    );
    let t = &diff.totals;
    let _ = writeln!(
        out,
        "{:<22} {:<18} {:<20} {:<20} {:<16}",
        t.crate_name,
        fmt_delta(t.free_before, t.free_after),
        fmt_delta(t.alloc_diags_before, t.alloc_diags_after),
        fmt_delta(t.direct_cond_before, t.direct_cond_after),
        fmt_delta(t.unknown_before, t.unknown_after),
    );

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
        }
        if diff.improvements.len() > 25 {
            let _ = writeln!(out, "  ... and {} more", diff.improvements.len() - 25);
        }
    }

    out
}
