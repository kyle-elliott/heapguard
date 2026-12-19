//! The tests of the comparison of two workspace reports.

use super::*;
use crate::{
    ExprReportEntry, LintCategory, ProjectedDiagnostic, ReportCondition, TargetKind, UnknownWitness,
};
use heapguard_analysis::SourceSpan;
use heapguard_models::{EffectSummary, ExtendedEffects, HeapEffects};

/// A function of `key` with `effects` and the conditions `conditions`.
fn function(key: &str, effects: EffectSummary, conditions: &[&str]) -> FunctionReportEntry {
    let free = effects.is_alloc_and_realloc_free() && conditions.is_empty();
    FunctionReportEntry {
        key: key.into(),
        conditions_not_recorded: false,
        is_local: true,
        effects,
        hot_effects: None,
        extended_effects: ExtendedEffects::empty(),
        allocation_free: free,
        hot_allocation_free: free,
        asserted_alloc_free: false,
        primary_witness: None,
        primary_witness_locations: None,
        unknown_witness: None,
        extended_witnesses: Vec::new(),
        conditions: conditions
            .iter()
            .map(|&text| ReportCondition {
                text: text.into(),
                trait_method: None,
                on: "T".into(),
                witness: vec![key.into(), text.into()],
                locations: vec![None, None],
                cold: false,
            })
            .collect(),
        contracts: Vec::new(),
        generic_item: None,
    }
}

/// A workspace report of `crates`, each a name and its functions with their allocation
/// sites.
fn report(crates: &[(&str, Vec<(FunctionReportEntry, usize)>)]) -> WorkspaceReport {
    WorkspaceReport::from_crates(
        crates
            .iter()
            .map(|(name, functions)| {
                let diagnostics = functions
                    .iter()
                    .flat_map(|(f, sites)| {
                        let diag = ExprReportEntry {
                            function: f.key.clone(),
                            span: SourceSpan::default(),
                            diagnostic: ProjectedDiagnostic {
                                category: LintCategory::HeapAllocation,
                                headline: "Heap allocation".into(),
                                witness_tree: String::new(),
                                condition: None,
                                size: None,
                                call_edges: 0,
                                cold: false,
                            },
                            witness: vec![f.key.clone(), "Box::new".into()],
                            witness_locations: Vec::new(),
                        };
                        std::iter::repeat_n(diag, *sites)
                    })
                    .collect();
                CrateReport {
                    schema_version: SCHEMA_VERSION,
                    crate_name: (*name).into(),
                    package: (*name).into(),
                    target_kind: TargetKind::Lib,
                    is_bin: false,
                    rule_matches: Vec::new(),
                    contract_violations: Vec::new(),
                    functions: functions.iter().map(|(f, _)| f.clone()).collect(),
                    instances: Vec::new(),
                    diagnostics,
                }
            })
            .collect(),
    )
}

#[test]
fn diff_reports_reads_baselines_of_schema_2_by_their_completeness() {
    let free = EffectSummary::bottom();
    let unknown = EffectSummary::unknown();
    let clone = "<T as std::clone::Clone>::clone";
    let after = report(&[
        (
            "demo",
            vec![
                (function("first_clone::<T>", free, &[clone]), 0),
                (function("both::<T>", unknown, &[clone]), 0),
                (function("caller", free, &[]), 0),
                (function("clear_all::<T>", free, &["drop(T)"]), 0),
                (function("added", free, &[]), 0),
            ],
        ),
        ("fresh", vec![(function("new_crate", free, &[]), 0)]),
    ]);
    // The report of HeapGuard 0.2: `first_clone::<T>` is incomplete only through the clone of
    // `T`, `both::<T>` also through a `dyn` call, and `caller` through a summary;
    // `clear_all::<T>` is complete and allocation-free, as 0.2 saw no drop of its `T`s.
    let mut before = serde_json::to_value(report(&[(
        "demo",
        vec![
            (function("first_clone::<T>", unknown, &[]), 0),
            (function("both::<T>", unknown, &[]), 0),
            (function("caller", unknown, &[]), 0),
            (function("clear_all::<T>", free, &[]), 0),
            (function("removed", free, &[]), 0),
        ],
    )]))
    .unwrap();
    before["schema_version"] = 2.into();
    before["crates"][0]["schema_version"] = 2.into();
    for (index, reason) in ["type_parameter", "unresolved", "unresolved"]
        .into_iter()
        .enumerate()
    {
        before["crates"][0]["functions"][index]["incomplete_reason"] = reason.into();
    }
    let before: WorkspaceReport = serde_json::from_value(before).unwrap();

    let diff = diff_reports(&before, &after).unwrap();
    let regressions: Vec<_> = diff
        .regressions
        .iter()
        .map(|d| (d.function.as_str(), d.kind, d.conditions_added.as_slice()))
        .collect();
    assert_eq!(
        regressions,
        [(
            "clear_all::<T>",
            FunctionDiffKind::GainedConditions,
            &["drop(T)".to_owned()][..]
        )],
        "a function complete in schema 2 had no condition"
    );
    let improvements: Vec<_> = diff
        .improvements
        .iter()
        .map(|d| (d.function.as_str(), d.kind))
        .collect();
    assert_eq!(
        improvements,
        [("caller", FunctionDiffKind::BecameAllocationFree)],
        "the generic functions that schema 2 records incomplete do not compare"
    );
    let unpaired: Vec<_> = diff
        .crates
        .iter()
        .chain([&diff.totals])
        .map(|c| (c.crate_name.as_str(), c.unpaired_before, c.unpaired_after))
        .collect();
    assert_eq!(unpaired, [("demo", 1, 1), ("fresh", 0, 1), ("TOTAL", 1, 2)]);
    let rendered = render_diff(&diff);
    assert!(
        rendered.contains("  unpaired functions   1 before, 2 after"),
        "{rendered}"
    );
    assert!(
        !render_diff(&diff_reports(&after, &after).unwrap()).contains("unpaired"),
        "{rendered}"
    );

    // HeapGuard 0.1 wrote schema 1; a later version may write a schema that this one cannot
    // read.
    let mut old = before.clone();
    old.crates[0].schema_version = 1;
    let error = diff_reports(&old, &after).unwrap_err();
    assert_eq!(
        error,
        UnsupportedSchema {
            baseline: true,
            schema_version: 1
        }
    );
    assert!(
        error
            .to_string()
            .contains("regenerate it with cargo-heapguard"),
        "{error}"
    );
    let mut newer = after.clone();
    newer.schema_version = SCHEMA_VERSION + 1;
    assert_eq!(
        diff_reports(&before, &newer),
        Err(UnsupportedSchema {
            baseline: false,
            schema_version: SCHEMA_VERSION + 1
        })
    );
}

/// One side of a row of [`diff_reports_classifies_changes_of_completeness_and_conditions`]: the
/// effects, the allocation sites and the conditions of the function `f`.
type Side = (EffectSummary, usize, &'static [&'static str]);

/// A row of [`diff_reports_classifies_changes_of_completeness_and_conditions`]: its name, the
/// function before and after, and the kinds of its regressions and improvements.
type Row = (
    &'static str,
    Side,
    Side,
    &'static [FunctionDiffKind],
    &'static [FunctionDiffKind],
);

#[test]
fn diff_reports_classifies_changes_of_completeness_and_conditions() {
    type K = FunctionDiffKind;
    let free = EffectSummary::bottom();
    let alloc = EffectSummary::definite(HeapEffects::ALLOCATE);
    // Allocates and calls something unresolved, such as a `dyn` method.
    let alloc_unknown = alloc.join(EffectSummary::unknown());
    let kinds = |entries: &[FunctionDiff]| entries.iter().map(|e| e.kind).collect::<Vec<_>>();
    let rows: [Row; 14] = [
        (
            "allocating turns complete",
            (alloc_unknown, 1, &[]),
            (alloc, 1, &[]),
            &[],
            &[K::BecameComplete],
        ),
        (
            "allocating turns incomplete",
            (alloc, 1, &[]),
            (alloc_unknown, 1, &[]),
            &[K::BecameUnknown],
            &[],
        ),
        (
            "allocating stays incomplete",
            (alloc_unknown, 1, &[]),
            (alloc_unknown, 1, &[]),
            &[],
            &[],
        ),
        (
            "allocation-free turns allocating and incomplete",
            (free, 0, &[]),
            (alloc_unknown, 1, &[]),
            &[K::BecameAllocating],
            &[],
        ),
        (
            "turns incomplete with fewer sites",
            (alloc, 2, &[]),
            (alloc_unknown, 1, &[]),
            &[K::BecameUnknown],
            &[],
        ),
        (
            "turns complete with more sites",
            (EffectSummary::unknown(), 0, &[]),
            (alloc, 1, &[]),
            &[K::MoreAllocationSites],
            &[],
        ),
        (
            "allocating and incomplete turns allocation-free",
            (alloc_unknown, 1, &[]),
            (free, 0, &[]),
            &[],
            &[K::BecameAllocationFree],
        ),
        (
            "allocation-free gains a condition",
            (free, 0, &[]),
            (free, 0, &["A"]),
            &[K::GainedConditions],
            &[],
        ),
        (
            "allocation-free under a condition turns allocating",
            (free, 0, &["A"]),
            (alloc, 1, &["A"]),
            &[K::BecameAllocating],
            &[],
        ),
        (
            "allocation-free under a condition loses it",
            (free, 0, &["A"]),
            (free, 0, &[]),
            &[],
            &[K::BecameAllocationFree],
        ),
        (
            "loses one of two conditions",
            (free, 0, &["A", "B"]),
            (free, 0, &["B"]),
            &[],
            &[K::LostConditions],
        ),
        (
            "trades a condition for another",
            (free, 0, &["A"]),
            (free, 0, &["B"]),
            &[K::GainedConditions],
            &[],
        ),
        (
            "gains a condition with fewer sites",
            (alloc, 2, &[]),
            (alloc, 1, &["A"]),
            &[K::GainedConditions],
            &[],
        ),
        (
            "loses a condition with more sites",
            (alloc, 1, &["A", "B"]),
            (alloc, 2, &["A"]),
            &[K::MoreAllocationSites],
            &[],
        ),
    ];
    let report_of = |(effects, sites, conditions): Side| {
        report(&[("demo", vec![(function("f", effects, conditions), sites)])])
    };
    for (name, before, after, regressions, improvements) in rows {
        let d = diff_reports(&report_of(before), &report_of(after)).unwrap();
        assert_eq!(kinds(&d.regressions), regressions, "{name}: regressions");
        assert_eq!(kinds(&d.improvements), improvements, "{name}: improvements");
    }

    let d = diff_reports(
        &report_of((free, 0, &["A", "B"])),
        &report_of((free, 0, &["B", "C"])),
    )
    .unwrap();
    assert_eq!(
        (
            &d.regressions[0].conditions_added,
            &d.regressions[0].conditions_removed
        ),
        (&vec!["C".to_owned()], &vec!["A".to_owned()])
    );
    let rendered = render_diff(&d);
    assert!(
        rendered.contains(
            "  [-] demo::f [new conditions] (sites: 0 -> 0)\n      conditions: +`C`, -`A`\n"
        ),
        "{rendered}"
    );
}

#[test]
fn diff_entries_give_the_verdicts_and_the_witness_of_the_change() {
    type V = FunctionVerdict;
    type VerdictRow = (&'static str, Side, Side, (V, V), &'static str);
    let free = EffectSummary::bottom();
    let alloc = EffectSummary::definite(HeapEffects::ALLOCATE);
    let alloc_unknown = alloc.join(EffectSummary::unknown());
    // The function `f` with its witnesses named after the report, `before` or `after`.
    let report_of = |side: &str, (effects, sites, conditions): Side| {
        let mut f = function("f", effects, conditions);
        f.primary_witness = Some(vec![format!("{side} primary")]);
        f.unknown_witness = effects.incomplete.then(|| UnknownWitness {
            frames: vec![format!("{side} unknown")],
            locations: vec![None],
            condition: "unresolved dynamic dispatch".into(),
        });
        for condition in &mut f.conditions {
            condition.witness = vec![format!("{side} {}", condition.text)];
        }
        report(&[("demo", vec![(f, sites)])])
    };
    // (name, before, after, the verdicts before and after, the witness of the change)
    let rows: [VerdictRow; 6] = [
        (
            "becomes allocating",
            (free, 0, &[]),
            (alloc, 1, &[]),
            (V::AllocationFree, V::Allocating),
            "after primary",
        ),
        (
            "becomes complete",
            (alloc_unknown, 1, &[]),
            (alloc, 1, &[]),
            (V::Allocating, V::Allocating),
            "before unknown",
        ),
        (
            "becomes incomplete",
            (free, 0, &[]),
            (EffectSummary::unknown(), 0, &[]),
            (V::AllocationFree, V::Incomplete),
            "after unknown",
        ),
        (
            "gains a condition",
            (free, 0, &["A"]),
            (free, 0, &["A", "B"]),
            (V::AllocationFreeIfConditions, V::AllocationFreeIfConditions),
            "after B",
        ),
        (
            "loses a condition",
            (alloc, 1, &["A", "B"]),
            (alloc, 1, &["B"]),
            (V::Allocating, V::Allocating),
            "before A",
        ),
        (
            "loses its only condition",
            (free, 0, &["A"]),
            (free, 0, &[]),
            (V::AllocationFreeIfConditions, V::AllocationFree),
            "before primary",
        ),
    ];
    for (name, before, after, verdicts, witness) in rows {
        let d = diff_reports(&report_of("before", before), &report_of("after", after)).unwrap();
        let changes: Vec<_> = d
            .regressions
            .iter()
            .chain(&d.improvements)
            .map(|e| {
                (
                    (e.verdict_before, e.verdict_after),
                    e.change_witness.clone(),
                )
            })
            .collect();
        assert_eq!(
            changes,
            [(verdicts, Some(vec![witness.to_owned()]))],
            "{name}"
        );
    }
}
