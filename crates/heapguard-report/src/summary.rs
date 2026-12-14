//! The terminal tables of a workspace report: the summary, the hotspots and the effect card.

use crate::diagnostic::{COLD_PATH_NOTE, write_witness_tree_lines};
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
        let has_both_targets = report
            .crates
            .iter()
            .any(|other| other.crate_name == c.crate_name && other.is_bin != c.is_bin);
        let label = if c.is_bin && has_both_targets {
            format!("{} (bin)", c.crate_name)
        } else {
            c.crate_name.clone()
        };
        let counts = c.counts(ignore_cold);
        tot_funcs += counts.funcs;
        tot_free += counts.free;
        tot_direct += counts.direct;
        tot_cond += counts.cond;
        tot_trans += counts.trans;
        tot_unk += counts.unknown;
        let _ = writeln!(
            out,
            "{:<24} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7}",
            label,
            counts.funcs,
            counts.free,
            counts.direct,
            counts.cond,
            counts.trans,
            counts.unknown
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
    let mut counts: rustc_hash::FxHashMap<(&str, bool, &str), (usize, usize, usize)> =
        rustc_hash::FxHashMap::default();
    for c in &report.crates {
        for d in &c.diagnostics {
            if d.category.is_allocation() {
                let entry = counts
                    .entry((c.crate_name.as_str(), c.is_bin, d.function.as_str()))
                    .or_insert((0, 0, 0));
                entry.0 += 1;
                if d.category.is_direct_or_conditional() {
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
    for ((krate, _, func), (total, direct, max_depth)) in ranked.into_iter().take(top_n) {
        let _ = writeln!(
            out,
            "{total:>5}  {direct:>6}  {max_depth:>5}  {krate}::{func}"
        );
    }
    out
}
