//! The comparison of two workspace reports: regressions and improvements by function.

use crate::crate_id::{CrateId, TargetKind};
use crate::key_syntax::{KeyForm, spell};
use crate::report::{CrateReport, FunctionReportEntry, WorkspaceReport};
use crate::summary::CrateCounts;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt::Write;
use std::ops::AddAssign;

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

/// The allocation diagnostics of each function of `crates`, by the name that they give it
/// ([`diag_name`]).
fn diag_counts_by_fn<'a>(crates: &[&'a CrateReport]) -> FxHashMap<&'a str, usize> {
    let mut map: FxHashMap<&'a str, usize> = FxHashMap::default();
    for d in crates.iter().flat_map(|c| &c.diagnostics) {
        if d.diagnostic.category.is_allocation() {
            *map.entry(d.function.as_str()).or_insert(0) += 1;
        }
    }
    map
}

/// The name of `f` in the diagnostics of its crate: its key in schema 2, its display name in a
/// report of schema 1.
fn diag_name(f: &FunctionReportEntry) -> &str {
    f.legacy_display_name.as_deref().unwrap_or(&f.key)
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

/// The keys of one side of a crate pair, among the functions that the passes before left, that
/// read alike in one [`KeyForm`]: none, one, or several, which pair with none.
#[derive(Debug, Clone, Copy, Default)]
enum Spelled<'a> {
    #[default]
    None,
    One(&'a str),
    Several,
}

impl<'a> Spelled<'a> {
    /// Counts `key` among them.
    fn add(&mut self, key: &'a str) {
        *self = match *self {
            Self::None => Self::One(key),
            Self::One(one) if one == key => Self::One(one),
            Self::One(_) | Self::Several => Self::Several,
        };
    }
}

/// Pairs the functions of the crates `after` with those of the crates `before`: by key, then,
/// when one side is a report of schema 1, among the functions that are left, by their keys in
/// [`KeyForm::Pairing`] and then in [`KeyForm::LoosePairing`], where a spelling is that of one
/// key of each side. Calls `pair` with each pair, the function of `before` first, and returns the
/// counts of the functions left without a partner.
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
    let mut a_left = Vec::new();
    for c in after {
        for af in &c.functions {
            if let Some(b) = b_fns.get(af.key.as_str()) {
                b.paired.set(true);
                pair(b.entry, af);
            } else {
                a_left.push(af);
            }
        }
    }
    let legacy = before.iter().chain(after).any(|c| c.schema_version < 2);
    if legacy {
        for form in [KeyForm::Pairing, KeyForm::LoosePairing] {
            if a_left.is_empty() || b_fns.values().all(|b| b.paired.get()) {
                break;
            }
            a_left = pair_by_spelling(&b_fns, a_left, form, &mut pair);
        }
    }
    Unpaired {
        before: before
            .iter()
            .flat_map(|c| &c.functions)
            .filter(|f| !b_fns[f.key.as_str()].paired.get())
            .count(),
        after: a_left.len(),
    }
}

/// Pairs the functions `a_left` of the candidate with the functions of `b_fns` that no function
/// pairs with yet, where their keys in the form `form` are those of one function of each side.
/// Calls `pair` with each pair and returns the functions of `a_left` left without a partner.
fn pair_by_spelling<'a>(
    b_fns: &FxHashMap<&'a str, Baseline<'a>>,
    a_left: Vec<&'a FunctionReportEntry>,
    form: KeyForm,
    pair: &mut impl FnMut(&'a FunctionReportEntry, &'a FunctionReportEntry),
) -> Vec<&'a FunctionReportEntry> {
    let a_spelled: Vec<_> = a_left
        .into_iter()
        .map(|af| (spell(&af.key, form), af))
        .collect();
    let b_spelled: Vec<_> = b_fns
        .iter()
        .filter(|(_, b)| !b.paired.get())
        .map(|(&key, _)| (spell(key, form), key))
        .collect();
    let mut by_spelling: FxHashMap<&str, [Spelled<'a>; 2]> = FxHashMap::default();
    for (spelling, key) in &b_spelled {
        by_spelling.entry(spelling).or_default()[0].add(key);
    }
    for (spelling, af) in &a_spelled {
        by_spelling.entry(spelling).or_default()[1].add(&af.key);
    }
    a_spelled
        .iter()
        .filter_map(|(spelling, af)| {
            if let [Spelled::One(key), Spelled::One(_)] = by_spelling[spelling.as_str()] {
                let b = &b_fns[key];
                b.paired.set(true);
                pair(b.entry, af);
                None
            } else {
                Some(*af)
            }
        })
        .collect()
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
/// pair by crate name and whether they are binaries. The functions of two paired crates pair by
/// key; when one report is of schema 1 (HeapGuard 0.1), then by their keys as both schemas can
/// spell them (without crate hashes, lifetimes, the default allocator, `<impl ..>` paths and
/// `core::`/`alloc::` spellings) where that pairs one function with one. Each crate counts the
/// functions that pair with none, and so do those of a crate that only one report holds.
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
                let sb = b_sites.get(diag_name(bf)).copied().unwrap_or(0);
                let sa = a_sites.get(diag_name(af)).copied().unwrap_or(0);
                let Some(kind) = FunctionDiffKind::of_change(bf, af, sb, sa) else {
                    return;
                };
                let entry = FunctionDiff {
                    crate_name: label.clone(),
                    function: af.key.clone(),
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

    ReportDiff {
        crates,
        totals: CrateDiff::new(
            "TOTAL".to_owned(),
            total_before,
            total_after,
            total_unpaired,
        ),
        regressions,
        improvements,
    }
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
        write_unpaired(&mut out, c);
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
    write_unpaired(&mut out, t);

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ExprReportEntry, LintCategory, ProjectedDiagnostic, SCHEMA_VERSION};
    use heapguard_analysis::SourceSpan;
    use heapguard_models::{EffectSummary, ExtendedEffects, HeapEffects};

    #[test]
    fn diff_reports_pairs_legacy_spellings_one_to_one_and_counts_the_rest() {
        // A function of `key` that allocates at `sites` diagnostics, or is allocation-free at none;
        // a report of schema 1 names it by its display name, `key` without its crate hash.
        let function = |key: &str, sites: usize, schema_version: u32| {
            let name = key.split('#').next().unwrap_or(key);
            let function = if schema_version < 2 { name } else { key };
            let effects = if sites == 0 {
                EffectSummary::bottom()
            } else {
                EffectSummary::definite(HeapEffects::ALLOCATE)
            };
            let entry = FunctionReportEntry {
                key: key.into(),
                legacy_display_name: (schema_version < 2).then(|| name.into()),
                is_local: true,
                effects,
                hot_effects: None,
                extended_effects: ExtendedEffects::empty(),
                allocation_free: sites == 0,
                hot_allocation_free: sites == 0,
                asserted_alloc_free: false,
                primary_witness: None,
                primary_witness_locations: None,
                unknown_witness: None,
                incomplete_reason: None,
                generic_item: None,
            };
            let diag = ExprReportEntry {
                function: function.into(),
                span: SourceSpan::default(),
                diagnostic: ProjectedDiagnostic {
                    category: LintCategory::HeapAllocation,
                    headline: "Heap allocation".into(),
                    witness_tree: String::new(),
                    condition: None,
                    size: None,
                    call_edges: 1,
                    cold: false,
                },
                witness: vec![key.into(), "Box::new".into()],
                witness_locations: Vec::new(),
            };
            (entry, vec![diag; sites])
        };
        let report = |schema_version: u32, crates: &[(&str, &[(&str, usize)])]| {
            WorkspaceReport::from_crates(
                crates
                    .iter()
                    .map(|&(name, functions)| {
                        let (functions, diagnostics): (Vec<_>, Vec<_>) = functions
                            .iter()
                            .map(|&(key, sites)| function(key, sites, schema_version))
                            .unzip();
                        CrateReport {
                            schema_version,
                            crate_name: name.into(),
                            package: name.into(),
                            target_kind: TargetKind::Lib,
                            is_bin: false,
                            rule_matches: Vec::new(),
                            functions,
                            instances: Vec::new(),
                            diagnostics: diagnostics.concat(),
                        }
                    })
                    .collect(),
            )
        };
        let before = report(
            1,
            &[(
                "demo",
                &[
                    // Regresses under its `std` spelling.
                    ("<T as core::default::Default>::default", 0),
                    // Keeps its site under its `std` spelling and without its crate hash.
                    (
                        "helper::<alloc::string::String, dep::Thing#0123456789abcdef>",
                        1,
                    ),
                    // Two spellings of `wrap::<std::cell::Cell<u8>>`: neither pairs.
                    ("wrap::<core::cell::Cell<u8>>", 0),
                    ("wrap::<alloc::cell::Cell<u8>>", 0),
                    ("removed", 0),
                    // Regresses with its trait by the last segment of its path.
                    ("<Frame as serde::Serialize>::serialize", 0),
                    // Two keys with one last segment of the trait: neither pairs.
                    ("<Frame as a::Encode>::encode", 0),
                    ("<Frame as b::Encode>::encode", 0),
                ],
            )],
        );
        let after = report(
            SCHEMA_VERSION,
            &[
                (
                    "demo",
                    &[
                        ("<T as std::default::Default>::default", 1),
                        ("helper::<std::string::String, dep@dep1::Thing>", 1),
                        ("wrap::<std::cell::Cell<u8>>", 1),
                        ("added", 1),
                        ("<Frame as serde_core::Serialize>::serialize", 1),
                        ("<Frame as c::Encode>::encode", 1),
                    ],
                ),
                ("fresh", &[("new_crate", 0)]),
            ],
        );

        let diff = diff_reports(&before, &after);
        let regressions: Vec<_> = diff
            .regressions
            .iter()
            .map(|r| (r.function.as_str(), r.kind, r.sites_before, r.sites_after))
            .collect();
        assert_eq!(
            regressions,
            [
                (
                    "<Frame as serde_core::Serialize>::serialize",
                    FunctionDiffKind::BecameAllocating,
                    0,
                    1
                ),
                (
                    "<T as std::default::Default>::default",
                    FunctionDiffKind::BecameAllocating,
                    0,
                    1
                )
            ]
        );
        assert_eq!(diff.improvements, []);
        let unpaired: Vec<_> = diff
            .crates
            .iter()
            .chain([&diff.totals])
            .map(|c| (c.crate_name.as_str(), c.unpaired_before, c.unpaired_after))
            .collect();
        assert_eq!(unpaired, [("demo", 5, 3), ("fresh", 0, 1), ("TOTAL", 5, 4)]);
        let rendered = render_diff(&diff);
        assert!(
            rendered.contains("  unpaired functions   5 before, 4 after"),
            "{rendered}"
        );
        assert!(!render_diff(&diff_reports(&after, &after)).contains("unpaired"));
        // Two reports of schema 2 pair by key alone.
        let respelled = report(
            SCHEMA_VERSION,
            &[("demo", &[("<T as core::default::Default>::default", 0)])],
        );
        let diff = diff_reports(&respelled, &after);
        assert_eq!(
            (
                diff.crates[0].unpaired_before,
                diff.crates[0].unpaired_after
            ),
            (1, 6)
        );
    }
}
