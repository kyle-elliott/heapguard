//! The terminal tables of a workspace report: the summary, the hotspots and the effect card.

use crate::diagnostic::LintCategory;
use crate::report::{FunctionReportEntry, WorkspaceReport};
use heapguard_models::ExtendedEffects;
use std::fmt::Write;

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
    let _ = writeln!(out, "{}::{}", crate_name, func.display_name);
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
    if !func.allocation_free && func.hot_allocation_free {
        let _ = writeln!(
            out,
            "    Cold paths only:   its effects run only on the way to a panic, an `Err` return or a `#[cold]` function"
        );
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
        for (idx, frame) in witness.iter().enumerate() {
            if idx == 0 {
                out.push_str("    ");
            } else {
                for _ in 0..(4 + 2 + (idx - 1) * 5) {
                    out.push(' ');
                }
                out.push_str("└─ ");
            }
            out.push_str(frame);
            if !frame.ends_with(')') {
                out.push_str("()");
            }
            if let Some(Some(location)) = locations.get(idx) {
                let _ = write!(out, "  at {location}");
            }
            out.push('\n');
        }
    }

    out
}

/// Render a concise terminal summary table across all analyzed crates in a workspace.
#[must_use]
pub fn render_workspace_summary(report: &WorkspaceReport) -> String {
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

    let mut tot_funcs = 0usize;
    let mut tot_free = 0usize;
    let mut tot_direct = 0usize;
    let mut tot_cond = 0usize;
    let mut tot_trans = 0usize;
    let mut tot_unk = 0usize;

    for c in &report.crates {
        let funcs = c.functions.len();
        let free = c.functions.iter().filter(|f| f.allocation_free).count();
        let mut direct = 0usize;
        let mut cond = 0usize;
        let mut trans = 0usize;
        let mut unk = 0usize;
        for d in &c.diagnostics {
            match d.category {
                LintCategory::HeapAllocation | LintCategory::HeapReallocation => direct += 1,
                LintCategory::HeapConditionalAllocation => cond += 1,
                LintCategory::HeapTransitiveAllocation => trans += 1,
                LintCategory::HeapUnknownEffect => unk += 1,
                LintCategory::HeapDeallocation => {}
            }
        }
        tot_funcs += funcs;
        tot_free += free;
        tot_direct += direct;
        tot_cond += cond;
        tot_trans += trans;
        tot_unk += unk;
        let _ = writeln!(
            out,
            "{:<24} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7}",
            c.crate_name, funcs, free, direct, cond, trans, unk
        );
    }

    let _ = writeln!(
        out,
        "--------------------------------------------------------------------------"
    );
    let _ = writeln!(
        out,
        "{:<24} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7}",
        "TOTAL", tot_funcs, tot_free, tot_direct, tot_cond, tot_trans, tot_unk
    );
    out
}

/// Render the top allocating functions across a workspace ranked by allocation site count.
#[must_use]
pub fn render_hotspots(report: &WorkspaceReport, top_n: usize) -> String {
    let mut counts: rustc_hash::FxHashMap<(&str, &str), (usize, usize, usize)> =
        rustc_hash::FxHashMap::default();
    for c in &report.crates {
        for d in &c.diagnostics {
            if matches!(
                d.category,
                LintCategory::HeapAllocation
                    | LintCategory::HeapReallocation
                    | LintCategory::HeapConditionalAllocation
                    | LintCategory::HeapTransitiveAllocation
            ) {
                let entry = counts
                    .entry((c.crate_name.as_str(), d.function.as_str()))
                    .or_insert((0, 0, 0));
                entry.0 += 1;
                if matches!(
                    d.category,
                    LintCategory::HeapAllocation | LintCategory::HeapConditionalAllocation
                ) {
                    entry.1 += 1;
                }
                entry.2 = entry.2.max(d.call_edges);
            }
        }
    }

    let mut ranked: Vec<_> = counts.into_iter().collect();
    ranked.sort_by(|a, b| {
        b.1.0
            .cmp(&a.1.0)
            .then_with(|| b.1.1.cmp(&a.1.1))
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut out = String::new();
    let _ = writeln!(out, "HeapGuard Top Allocation Hotspots (top {top_n})");
    let _ = writeln!(
        out,
        "================================================================================"
    );
    let _ = writeln!(
        out,
        "{:>5}  {:>6}  {:>5}  Function",
        "Sites", "Direct", "Depth"
    );
    let _ = writeln!(
        out,
        "--------------------------------------------------------------------------------"
    );
    for ((krate, func), (total, direct, max_depth)) in ranked.into_iter().take(top_n) {
        let _ = writeln!(
            out,
            "{total:>5}  {direct:>6}  {max_depth:>5}  {krate}::{func}"
        );
    }
    out
}
