//! The terminal tables of a workspace report: the summary, the hotspots and the effect card, and
//! the counts and crate names that they and the diff share.

use crate::diagnostic::{COLD_PATH_NOTE, CategoryBucket, LintCategory, write_witness_tree_lines};
use crate::report::{CrateReport, FunctionReportEntry, WorkspaceReport};
use heapguard_models::ExtendedEffects;
use rustc_hash::FxHashMap;
use std::fmt::Write;
use std::ops::AddAssign;

/// The diagnostics of a crate or a function that the tables count, by their column
/// ([`LintCategory::bucket`]); no column counts a deallocation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DiagnosticCounts {
    /// `Direct`: allocations and reallocations in the function itself.
    pub(crate) direct: usize,
    /// `Cond`: allocations under a condition in the function itself.
    pub(crate) cond: usize,
    /// `Trans`: allocations in callees.
    pub(crate) trans: usize,
    /// `Unknown`: effects that the analysis cannot resolve.
    pub(crate) unknown: usize,
}

impl DiagnosticCounts {
    /// Counts a diagnostic of `category` in its column.
    fn add(&mut self, category: LintCategory) {
        match category.bucket() {
            CategoryBucket::Direct => self.direct += 1,
            CategoryBucket::Conditional => self.cond += 1,
            CategoryBucket::Transitive => self.trans += 1,
            CategoryBucket::Unknown => self.unknown += 1,
            CategoryBucket::Deallocation => {}
        }
    }

    /// The allocation diagnostics: `Direct`, `Cond` and `Trans`.
    pub(crate) const fn allocations(self) -> usize {
        self.direct + self.cond + self.trans
    }

    /// The allocations in the function itself: `Direct` and `Cond`.
    pub(crate) const fn direct_cond(self) -> usize {
        self.direct + self.cond
    }
}

impl AddAssign for DiagnosticCounts {
    fn add_assign(&mut self, other: Self) {
        self.direct += other.direct;
        self.cond += other.cond;
        self.trans += other.trans;
        self.unknown += other.unknown;
    }
}

/// The functions and diagnostics of a crate that the summary and the diff count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CrateCounts {
    /// The local functions.
    pub(crate) funcs: usize,
    /// The allocation-free local functions.
    pub(crate) free: usize,
    /// The diagnostics.
    pub(crate) diagnostics: DiagnosticCounts,
}

impl CrateCounts {
    /// The counts of `report`, judging `free` on hot paths when `ignore_cold` is set.
    pub(crate) fn of(report: &CrateReport, ignore_cold: bool) -> Self {
        let mut diagnostics = DiagnosticCounts::default();
        for d in &report.diagnostics {
            diagnostics.add(d.diagnostic.category);
        }
        Self {
            funcs: report.functions.len(),
            free: report
                .functions
                .iter()
                .filter(|f| f.is_allocation_free(ignore_cold))
                .count(),
            diagnostics,
        }
    }
}

impl AddAssign for CrateCounts {
    fn add_assign(&mut self, other: Self) {
        self.funcs += other.funcs;
        self.free += other.free;
        self.diagnostics += other.diagnostics;
    }
}

/// The label of the crate `name` of `report` ([`crate_label`]).
fn workspace_crate_label(report: &WorkspaceReport, name: &str, is_bin: bool) -> String {
    crate_label(name, is_bin, || {
        report
            .crates
            .iter()
            .any(|c| c.crate_name == name && !c.is_bin)
    })
}

/// The name of a crate in the tables: `name (bin)` for a binary crate when `has_library` says
/// that the report also holds a library crate of the same name, else `name`.
pub(crate) fn crate_label(name: &str, is_bin: bool, has_library: impl FnOnce() -> bool) -> String {
    if is_bin && has_library() {
        format!("{name} (bin)")
    } else {
        name.to_owned()
    }
}

/// Render the full per-function effect summary card (Section 12):
///
/// ```text
/// decode_instruction
///
/// Effects:
///     Heap allocation:   May
///     Heap reallocation: May
///     Heap deallocation: None
///     Atomics:           None
///     Locks:             None
///     Blocking:          None
///     Panic:             May
///     I/O:               None
///     FFI:               None
/// ```
#[must_use]
pub fn render_effect_card(crate_name: &str, func: &FunctionReportEntry) -> String {
    let mut out = String::new();
    if func.is_local {
        let _ = writeln!(out, "{}::{}", crate_name, func.display_name);
    } else {
        // An instance that another crate analyzed: its name already holds its own crate.
        let _ = writeln!(out, "{} (analyzed in {crate_name})", func.display_name);
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "Effects:");

    let alloc_status = if func.effects.must_allocate() {
        "Must"
    } else if func.effects.may_allocate() {
        "May"
    } else if func.effects.incomplete {
        "Unknown"
    } else {
        "None"
    };
    let realloc_status = if func.effects.may_reallocate() {
        "May"
    } else if func.effects.incomplete {
        "Unknown"
    } else {
        "None"
    };
    let dealloc_status = if func.effects.may_deallocate() {
        "May"
    } else if func.effects.incomplete {
        "Unknown"
    } else {
        "None"
    };

    let ext = func.extended_effects;
    let flag_label =
        |flag: ExtendedEffects| -> &'static str { if ext.contains(flag) { "May" } else { "None" } };

    let _ = writeln!(out, "    Heap allocation:   {alloc_status}");
    let _ = writeln!(out, "    Heap reallocation: {realloc_status}");
    let _ = writeln!(out, "    Heap deallocation: {dealloc_status}");
    let _ = writeln!(
        out,
        "    Atomics:           {}",
        flag_label(ExtendedEffects::ATOMIC)
    );
    let _ = writeln!(
        out,
        "    Locks:             {}",
        flag_label(ExtendedEffects::LOCK)
    );
    let _ = writeln!(
        out,
        "    Blocking:          {}",
        flag_label(ExtendedEffects::BLOCKING)
    );
    let _ = writeln!(
        out,
        "    Panic:             {}",
        flag_label(ExtendedEffects::PANIC)
    );
    let _ = writeln!(
        out,
        "    I/O:               {}",
        flag_label(ExtendedEffects::IO)
    );
    let _ = writeln!(
        out,
        "    FFI:               {}",
        flag_label(ExtendedEffects::FFI)
    );
    if !func.is_allocation_free(false) && func.is_allocation_free(true) {
        let _ = writeln!(out, "    Cold paths only:   {COLD_PATH_NOTE}");
    }

    if let Some(witness) = &func.primary_witness
        && !witness.is_empty()
    {
        let _ = writeln!(out);
        let _ = writeln!(out, "Primary allocation witness:");
        let locations = func
            .primary_witness_locations
            .as_deref()
            .unwrap_or_default();
        write_witness_tree_lines(
            &mut out,
            4,
            true,
            witness.iter().enumerate().map(|(idx, frame)| {
                let loc = locations.get(idx).and_then(|l| l.as_deref());
                (frame.as_str(), None, loc)
            }),
        );
    }

    // An unknown primary witness is already printed above.
    if let Some(unknown) = &func.unknown_witness
        && func.primary_witness.as_ref() != Some(&unknown.frames)
    {
        let _ = writeln!(out);
        let _ = writeln!(out, "Unknown effect witness ({}):", unknown.condition);
        write_witness_tree_lines(
            &mut out,
            4,
            true,
            unknown.frames.iter().enumerate().map(|(idx, frame)| {
                let loc = unknown.locations.get(idx).and_then(|l| l.as_deref());
                (frame.as_str(), None, loc)
            }),
        );
    }

    out
}

/// Render a concise terminal summary table across all analyzed crates in a workspace.
///
/// When `ignore_cold` is true, the `Free` column counts functions whose hot paths are
/// allocation-free.
#[must_use]
pub fn render_workspace_summary(report: &WorkspaceReport, ignore_cold: bool) -> String {
    let row = |out: &mut String, label: &str, counts: CrateCounts| {
        let d = counts.diagnostics;
        let _ = writeln!(
            out,
            "{label:<24} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7}",
            counts.funcs, counts.free, d.direct, d.cond, d.trans, d.unknown
        );
    };
    let mut out = String::new();
    let _ = writeln!(out, "HeapGuard Analysis Summary");
    let _ = writeln!(
        out,
        "=========================================================================="
    );
    let _ = writeln!(
        out,
        "{:<24} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7}",
        "Crate", "Funcs", "Free", "Direct", "Cond", "Trans", "Unknown"
    );
    let _ = writeln!(
        out,
        "--------------------------------------------------------------------------"
    );

    let mut total = CrateCounts::default();
    for c in &report.crates {
        let label = workspace_crate_label(report, &c.crate_name, c.is_bin);
        let counts = CrateCounts::of(c, ignore_cold);
        total += counts;
        row(&mut out, &label, counts);
    }

    let _ = writeln!(
        out,
        "--------------------------------------------------------------------------"
    );
    row(&mut out, "TOTAL", total);
    out
}

/// Render the top allocating functions across a workspace ranked by allocation site count, with
/// the `Direct`, `Cond` and `Trans` columns of [`render_workspace_summary`].
#[must_use]
pub fn render_hotspots(report: &WorkspaceReport, top_n: usize) -> String {
    let mut by_function: FxHashMap<(&str, bool, &str), (DiagnosticCounts, usize)> =
        FxHashMap::default();
    for c in &report.crates {
        for d in &c.diagnostics {
            let diagnostic = &d.diagnostic;
            if diagnostic.category.is_allocation() {
                let (counts, max_depth) = by_function
                    .entry((c.crate_name.as_str(), c.is_bin, d.function.as_str()))
                    .or_default();
                counts.add(diagnostic.category);
                *max_depth = (*max_depth).max(diagnostic.call_edges);
            }
        }
    }

    let mut ranked: Vec<_> = by_function.into_iter().collect();
    ranked.sort_by(|(a_key, (a, _)), (b_key, (b, _))| {
        b.allocations()
            .cmp(&a.allocations())
            .then_with(|| b.direct_cond().cmp(&a.direct_cond()))
            .then_with(|| a_key.cmp(b_key))
    });

    let mut out = String::new();
    let _ = writeln!(out, "HeapGuard Top Allocation Hotspots (top {top_n})");
    let _ = writeln!(
        out,
        "================================================================================"
    );
    let _ = writeln!(
        out,
        "{:>5}  {:>6}  {:>6}  {:>6}  {:>5}  Function",
        "Sites", "Direct", "Cond", "Trans", "Depth"
    );
    let _ = writeln!(
        out,
        "--------------------------------------------------------------------------------"
    );
    for ((krate, is_bin, func), (counts, max_depth)) in ranked.into_iter().take(top_n) {
        let label = workspace_crate_label(report, krate, is_bin);
        let _ = writeln!(
            out,
            "{:>5}  {:>6}  {:>6}  {:>6}  {max_depth:>5}  {label}::{func}",
            counts.allocations(),
            counts.direct,
            counts.cond,
            counts.trans
        );
    }
    out
}
