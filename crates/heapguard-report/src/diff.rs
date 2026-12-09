//! The comparison of two workspace reports: regressions and improvements by function.

use crate::report::{CrateReport, FunctionReportEntry, WorkspaceReport};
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

/// Classification of a per-function allocation change between two reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FunctionDiffKind {
    /// Was proven allocation-free, now allocates.
    BecameAllocating,
    /// Was proven allocation-free, now has unresolved/unknown effects.
    BecameUnknown,
    /// Still allocating, but gained allocation sites.
    MoreAllocationSites,
    /// Was allocating or unknown, now proven allocation-free!
    BecameAllocationFree,
    /// Still allocating, but reduced allocation sites!
    FewerAllocationSites,
}

impl FunctionDiffKind {
    #[must_use]
    /// The change makes the function worse.
    pub const fn is_regression(self) -> bool {
        matches!(
            self,
            Self::BecameAllocating | Self::BecameUnknown | Self::MoreAllocationSites
        )
    }

    #[must_use]
    /// The phrase that the diff table shows.
    pub const fn label(self) -> &'static str {
        match self {
            Self::BecameAllocating => "alloc-free -> allocating",
            Self::BecameUnknown => "alloc-free -> unknown",
            Self::MoreAllocationSites => "more alloc sites",
            Self::BecameAllocationFree => "now alloc-free",
            Self::FewerAllocationSites => "fewer alloc sites",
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

fn crate_counts(cr: Option<&CrateReport>) -> (usize, usize, usize, usize, usize) {
    let Some(c) = cr else {
        return (0, 0, 0, 0, 0);
    };
    let funcs = c.functions.len();
    let free = c.functions.iter().filter(|f| f.allocation_free).count();
    let mut alloc_diags = 0usize;
    let mut direct_cond = 0usize;
    let mut unknown = 0usize;
    for d in &c.diagnostics {
        if d.category.is_allocation() {
            alloc_diags += 1;
        }
        if d.category.is_direct_or_conditional() {
            direct_cond += 1;
        }
        if d.category.is_unknown() {
            unknown += 1;
        }
    }
    (funcs, free, alloc_diags, direct_cond, unknown)
}

fn diag_counts_by_fn<'a>(cr: &'a CrateReport) -> FxHashMap<&'a str, usize> {
    let mut map: FxHashMap<&'a str, usize> = FxHashMap::default();
    for d in &cr.diagnostics {
        if d.category.is_allocation() {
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

/// Compare two `WorkspaceReport`s (`before` baseline vs. `after` candidate).
#[must_use]
pub fn diff_reports(before: &WorkspaceReport, after: &WorkspaceReport) -> ReportDiff {
    let before_map: FxHashMap<(&str, bool), &CrateReport> = before
        .crates
        .iter()
        .map(|c| ((c.crate_name.as_str(), c.is_bin), c))
        .collect();
    let after_map: FxHashMap<(&str, bool), &CrateReport> = after
        .crates
        .iter()
        .map(|c| ((c.crate_name.as_str(), c.is_bin), c))
        .collect();

    let mut all_keys: BTreeSet<(&str, bool)> = BTreeSet::new();
    all_keys.extend(before_map.keys().copied());
    all_keys.extend(after_map.keys().copied());

    let mut crates = Vec::with_capacity(all_keys.len());
    let mut totals = CrateDiff {
        crate_name: "TOTAL".to_owned(),
        ..CrateDiff::default()
    };
    let mut regressions = Vec::new();
    let mut improvements = Vec::new();

    for &key @ (name, is_bin) in &all_keys {
        let b_cr = before_map.get(&key).copied();
        let a_cr = after_map.get(&key).copied();
        let (fb, frb, adb, dcb, ub) = crate_counts(b_cr);
        let (fa, fra, ada, dca, ua) = crate_counts(a_cr);

        let has_both_targets =
            all_keys.contains(&(name, false)) && all_keys.contains(&(name, true));
        let label = if is_bin && has_both_targets {
            format!("{name} (bin)")
        } else {
            name.to_owned()
        };

        let cd = CrateDiff {
            crate_name: label.clone(),
            funcs_before: fb,
            funcs_after: fa,
            free_before: frb,
            free_after: fra,
            alloc_diags_before: adb,
            alloc_diags_after: ada,
            direct_cond_before: dcb,
            direct_cond_after: dca,
            unknown_before: ub,
            unknown_after: ua,
        };
        totals.funcs_before += fb;
        totals.funcs_after += fa;
        totals.free_before += frb;
        totals.free_after += fra;
        totals.alloc_diags_before += adb;
        totals.alloc_diags_after += ada;
        totals.direct_cond_before += dcb;
        totals.direct_cond_after += dca;
        totals.unknown_before += ub;
        totals.unknown_after += ua;
        crates.push(cd);

        if let (Some(bc), Some(ac)) = (b_cr, a_cr) {
            let b_fns: FxHashMap<&str, &FunctionReportEntry> =
                bc.functions.iter().map(|f| (fn_lookup_key(f), f)).collect();
            let b_sites = diag_counts_by_fn(bc);
            let a_sites = diag_counts_by_fn(ac);

            for af in &ac.functions {
                let Some(bf) = b_fns.get(fn_lookup_key(af)).copied() else {
                    continue;
                };
                let fn_name = af.display_name.as_str();
                let sb = b_sites.get(fn_name).copied().unwrap_or(0);
                let sa = a_sites.get(fn_name).copied().unwrap_or(0);

                if bf.allocation_free && !af.allocation_free {
                    let kind = if af.effects.may.allocates_or_reallocates() {
                        Some(FunctionDiffKind::BecameAllocating)
                    } else if af.effects.incomplete {
                        Some(FunctionDiffKind::BecameUnknown)
                    } else {
                        None
                    };
                    if let Some(kind) = kind {
                        regressions.push(FunctionDiff {
                            crate_name: label.clone(),
                            function: af.display_name.clone(),
                            kind,
                            sites_before: sb,
                            sites_after: sa,
                            primary_witness: af.primary_witness.clone(),
                        });
                    }
                } else if !bf.allocation_free && af.allocation_free {
                    improvements.push(FunctionDiff {
                        crate_name: label.clone(),
                        function: af.display_name.clone(),
                        kind: FunctionDiffKind::BecameAllocationFree,
                        sites_before: sb,
                        sites_after: sa,
                        primary_witness: None,
                    });
                } else if sa > sb {
                    regressions.push(FunctionDiff {
                        crate_name: label.clone(),
                        function: af.display_name.clone(),
                        kind: FunctionDiffKind::MoreAllocationSites,
                        sites_before: sb,
                        sites_after: sa,
                        primary_witness: af.primary_witness.clone(),
                    });
                } else if sa < sb {
                    improvements.push(FunctionDiff {
                        crate_name: label.clone(),
                        function: af.display_name.clone(),
                        kind: FunctionDiffKind::FewerAllocationSites,
                        sites_before: sb,
                        sites_after: sa,
                        primary_witness: af.primary_witness.clone(),
                    });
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
        totals,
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
