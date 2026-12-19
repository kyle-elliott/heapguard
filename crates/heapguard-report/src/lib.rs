//! Allocation witness rendering, diagnostic projection, structured JSON & SARIF 2.1.0
//! reporting, terminal summary tables, and cross-crate summary caching for HeapGuard.

mod config;
mod crate_id;
mod diagnostic;
mod diff;
mod json;
mod legacy_keys;
mod report;
mod sarif;
mod self_check;
mod summary;

#[doc(inline)]
pub use config::{
    CONFIG_PATH_ENV, DEFAULT_MAX_CALL_DEPTH, DEFAULT_MAX_FN_TARGETS, DiagnosticFilter,
    LEGACY_ENV_VARS, LintRunConfig, SCHEMA_VERSION, SELF_CHECK_ENV,
};
#[doc(inline)]
pub use crate_id::{CrateId, TargetKind};
#[doc(inline)]
pub use diagnostic::{
    COLD_PATH_NOTE, LintCategory, ProjectedDiagnostic, project_site, render_witness_tree,
    select_diagnostic_sites,
};
#[doc(inline)]
pub use diff::{CrateDiff, FunctionDiff, FunctionDiffKind, ReportDiff, diff_reports, render_diff};
#[doc(inline)]
pub use json::JsonFileError;
#[doc(inline)]
pub use report::{
    CachedFunctionSummary, CrateReport, CrateSummaryCache, ExprReportEntry, FunctionEffects,
    FunctionMatch, FunctionReportEntry, MAX_WORKSPACE_CHA_TARGETS, ReportKeys, ReportNodes,
    TraitImplSummary, UnknownWitness, UnresolvedTraitMethod, WorkspaceChaIndex, WorkspaceReport,
    checks_through_instances, holds_through_instances, normalize_path_text,
};
#[doc(inline)]
pub use sarif::to_sarif;
#[doc(inline)]
pub use self_check::{SelfCheck, SelfCheckReport};
#[doc(inline)]
pub use summary::{
    Hotspot, hotspots, render_effect_card, render_hotspots, render_workspace_summary,
};

#[cfg(test)]
mod tests {
    use super::*;
    use heapguard_analysis::{
        AllocationSite, CompilerNames, FrameName, InstanceId, ItemId, NameRenderer, NameStore,
        SourceSpan, Witness, WitnessFrame, WitnessId, WitnessStore,
    };
    use heapguard_models::{
        AbstractPredicate, AbstractSize, AllocationKind, EffectSummary, ExtendedEffects,
        HeapEffects,
    };

    /// The names of tests whose names are all static.
    struct NoCompilerNames;

    impl CompilerNames for NoCompilerNames {
        fn write_name(&self, _: u32, _: &mut String) {
            unreachable!("the tests name every frame with a static text");
        }
    }

    /// A frame named `name`.
    fn named(names: &mut NameStore, name: &'static str) -> WitnessFrame {
        WitnessFrame::named(FrameName::Fn(names.intern_static(name)))
    }

    #[test]
    fn renders_witness_tree_matching_spec() {
        let mut names = NameStore::new();
        let w = Witness {
            id: WitnessId(0),
            call_edges: 2,
            frames: vec![
                named(&mut names, "decode_instruction"),
                named(&mut names, "decode_operands"),
                named(&mut names, "Vec<Operand>::push"),
                named(&mut names, "RawVec::grow_one"),
                named(&mut names, "allocator::allocate"),
            ],
            rest: None,
        };
        let rendered = render_witness_tree(&w, &NameRenderer::new(&names, &NoCompilerNames));
        assert_eq!(
            rendered,
            "\
decode_instruction()
  └─ decode_operands()
       └─ Vec<Operand>::push()
            └─ RawVec::grow_one()
                 └─ allocator::allocate()"
        );
    }

    #[test]
    fn projects_all_diagnostic_headlines() {
        let mut names = NameStore::new();
        let mut store = WitnessStore::new();
        let frame = named(&mut names, "Box::<u64>::new");
        let wid = store.insert(vec![frame], 0);

        let direct = AllocationSite {
            kind: AllocationKind::Direct,
            effects: EffectSummary::definite(HeapEffects::ALLOCATE),
            size: AbstractSize::Exact(8),
            condition: AbstractPredicate::Always,
            witness: wid,
            span: SourceSpan::default(),
            target: names.intern_static("Box::<u64>::new"),
            call_edges: 0,
            is_unwind_path: false,
            detail: None,
            hot_effects: EffectSummary::definite(HeapEffects::ALLOCATE),
            cold: false,
        };
        let names = NameRenderer::new(&names, &NoCompilerNames);
        let proj = project_site(&direct, &store, &names);
        assert_eq!(proj.category, LintCategory::HeapAllocation);
        assert_eq!(proj.headline, "Heap allocation · 8 bytes");

        let transitive = AllocationSite {
            kind: AllocationKind::Transitive,
            call_edges: 3,
            ..direct.clone()
        };
        let proj_t = project_site(&transitive, &store, &names);
        assert_eq!(proj_t.category, LintCategory::HeapTransitiveAllocation);
        assert_eq!(proj_t.headline, "Transitive allocation · 3 call edges");

        let dyn_unknown = AllocationSite {
            kind: AllocationKind::Unknown,
            effects: EffectSummary::unknown(),
            condition: AbstractPredicate::UnresolvedDynamicDispatch,
            ..direct
        };
        let proj_u = project_site(&dyn_unknown, &store, &names);
        assert_eq!(proj_u.category, LintCategory::HeapUnknownEffect);
        assert_eq!(proj_u.headline, "Unknown · unresolved dynamic dispatch");
    }

    #[test]
    fn renders_effect_card_and_sarif() {
        let func = FunctionReportEntry {
            key: "decode_instruction".into(),
            legacy_display_name: None,
            is_local: true,
            effects: EffectSummary::conditional(HeapEffects::ALLOCATE | HeapEffects::REALLOCATE),
            hot_effects: None,
            extended_effects: ExtendedEffects::HEAP_ALLOCATE
                | ExtendedEffects::HEAP_REALLOCATE
                | ExtendedEffects::PANIC,
            allocation_free: false,
            hot_allocation_free: false,
            asserted_alloc_free: false,
            primary_witness: Some(vec![
                "decode_instruction".into(),
                "decode_operands".into(),
                "Vec<Operand>::push".into(),
            ]),
            primary_witness_locations: Some(vec![
                Some("src/decoder.rs:12:5".into()),
                Some("src/operands.rs:40:9".into()),
                None,
            ]),
            unknown_witness: None,
            incomplete_reason: None,
            generic_item: None,
        };
        let card = render_effect_card("decoder", &func);
        assert!(card.contains("Heap allocation:   May"));
        assert!(card.contains("Heap reallocation: May"));
        assert!(card.contains("Panic:             May"));
        assert!(card.contains("decode_operands()  at src/operands.rs:40:9"));
        assert!(card.contains("FFI:               None"));

        let ws = WorkspaceReport::from_crates(vec![CrateReport {
            schema_version: SCHEMA_VERSION,
            crate_name: "decoder".into(),
            package: "decoder".into(),
            target_kind: TargetKind::Lib,
            is_bin: false,
            functions: vec![func],
            instances: Vec::new(),
            diagnostics: vec![ExprReportEntry {
                function: "decode_instruction".into(),
                span: SourceSpan {
                    file: "src/decoder.rs".into(),
                    line: 12,
                    col: 5,
                    byte_start: 100,
                    byte_end: 120,
                },
                diagnostic: ProjectedDiagnostic {
                    category: LintCategory::HeapTransitiveAllocation,
                    headline: "Transitive allocation · 2 call edges".into(),
                    witness_tree: "decode_instruction()\n  └─ decode_operands()".into(),
                    condition: Some("condition: capacity exhausted".into()),
                    size: None,
                    call_edges: 2,
                    cold: false,
                },
                witness: vec!["decode_instruction".into(), "decode_operands".into()],
                witness_locations: vec![Some("src/decoder.rs:12:5".into()), None],
            }],
        }]);

        let sarif = to_sarif(&ws);
        assert_eq!(sarif["version"], "2.1.0");
        assert_eq!(
            sarif["runs"][0]["results"][0]["ruleId"],
            "heap_transitive_allocation"
        );
    }

    #[test]
    fn summary_and_hotspots_count_each_lint_in_the_same_column() {
        let diag = |category, call_edges| ExprReportEntry {
            function: "decode".into(),
            span: SourceSpan::default(),
            diagnostic: ProjectedDiagnostic {
                category,
                headline: String::new(),
                witness_tree: String::new(),
                condition: None,
                size: None,
                call_edges,
                cold: false,
            },
            witness: Vec::new(),
            witness_locations: Vec::new(),
        };
        let ws = WorkspaceReport::from_crates(vec![CrateReport {
            schema_version: SCHEMA_VERSION,
            crate_name: "decoder".into(),
            package: "decoder".into(),
            target_kind: TargetKind::Lib,
            is_bin: false,
            functions: Vec::new(),
            instances: Vec::new(),
            diagnostics: vec![
                diag(LintCategory::HeapAllocation, 0),
                diag(LintCategory::HeapReallocation, 0),
                diag(LintCategory::HeapConditionalAllocation, 0),
                diag(LintCategory::HeapTransitiveAllocation, 2),
                diag(LintCategory::HeapUnknownEffect, 0),
                diag(LintCategory::HeapDeallocation, 0),
            ],
        }]);
        let columns = |table: &str, row_start: &str| -> Vec<String> {
            table
                .lines()
                .find(|line| line.starts_with(row_start))
                .unwrap_or_else(|| panic!("no row `{row_start}` in:\n{table}"))
                .split_whitespace()
                .map(str::to_owned)
                .collect()
        };

        let summary = render_workspace_summary(&ws, false);
        assert_eq!(
            columns(&summary, "Crate"),
            [
                "Crate", "Funcs", "Free", "Direct", "Cond", "Trans", "Unknown"
            ]
        );
        assert_eq!(
            columns(&summary, "decoder"),
            ["decoder", "0", "0", "2", "1", "1", "1"]
        );
        let hotspots = render_hotspots(&ws, 10);
        assert_eq!(
            columns(&hotspots, "Sites"),
            ["Sites", "Direct", "Cond", "Trans", "Depth", "Function"]
        );
        assert_eq!(
            columns(&hotspots, "    4"),
            ["4", "2", "1", "1", "2", "decoder::decode"]
        );
    }

    #[test]
    fn workspace_cha_index_merge_open_and_blanket_guards() {
        // The stable crate ids: `core_lib` defines the traits and `plat_a` implements them, both in
        // the workspace; `ext_lib` is a dependency outside it, and so is another version of
        // `core_lib`, whose traits have the same paths. `PLAT_B` and `CORE_LIB_TWIN` are workspace
        // members whose `[lib] name` is that of `plat_a` and `core_lib`.
        const CORE_LIB: u64 = 1;
        const PLAT_A: u64 = 2;
        const EXT_LIB: u64 = 3;
        const OTHER_CORE_LIB: u64 = 4;
        const PLAT_B: u64 = 5;
        const CORE_LIB_TWIN: u64 = 6;
        // The trait methods: those of `core_lib`, of its twin, of the other version of `core_lib`
        // and of `ext_lib`.
        let codec = ItemId([CORE_LIB, 1]);
        let wide = ItemId([CORE_LIB, 2]);
        let blanket_trait = ItemId([CORE_LIB, 3]);
        let codec_twin = ItemId([CORE_LIB_TWIN, 1]);
        let other_codec = ItemId([OTHER_CORE_LIB, 1]);
        let sink = ItemId([EXT_LIB, 1]);
        let path = "core_lib::Codec::encode";
        let core_lib = CrateSummaryCache {
            schema_version: 1,
            crate_name: "core_lib".into(),
            stable_crate_id: CORE_LIB,
            ..Default::default()
        };
        let mut c1 = CrateSummaryCache {
            schema_version: 1,
            crate_name: "plat_a".into(),
            stable_crate_id: PLAT_A,
            ..Default::default()
        };
        let fast_codec = TraitImplSummary {
            impl_block: ItemId([PLAT_A, 10]),
            method: InstanceId([PLAT_A, 11]),
            name: "<FastCodec as Codec>::encode".into(),
            is_open_blanket: false,
            summary: CachedFunctionSummary {
                name: "<FastCodec as Codec>::encode".into(),
                effects: EffectSummary::bottom(),
                hot_effects: None,
                extended_effects: ExtendedEffects::empty(),
                witness_frames: Vec::new(),
                witness_locations: Vec::new(),
                call_edges: 0,
                predicate: AbstractPredicate::Never,
                incomplete_reason: None,
            },
        };
        c1.trait_impls.insert(sink, vec![fast_codec.clone()]);
        c1.trait_impls.insert(
            wide,
            (0..=MAX_WORKSPACE_CHA_TARGETS as u64)
                .map(|i| TraitImplSummary {
                    method: InstanceId([PLAT_A, 100 + i]),
                    ..fast_codec.clone()
                })
                .collect(),
        );
        c1.trait_impls.insert(codec, vec![fast_codec]);
        c1.trait_impls.insert(
            blanket_trait,
            vec![TraitImplSummary {
                impl_block: ItemId([PLAT_A, 20]),
                method: InstanceId([PLAT_A, 20]),
                name: "impl<T> BlanketTrait for T".into(),
                is_open_blanket: true,
                summary: CachedFunctionSummary {
                    name: "blanket".into(),
                    effects: EffectSummary::unknown(),
                    hot_effects: None,
                    extended_effects: ExtendedEffects::empty(),
                    witness_frames: Vec::new(),
                    witness_locations: Vec::new(),
                    call_edges: 0,
                    predicate: AbstractPredicate::Unknown,
                    incomplete_reason: Some(heapguard_analysis::IncompleteReason::Unresolved),
                },
            }],
        );

        let idx = WorkspaceChaIndex::merge_from_caches(&[core_lib.clone(), c1.clone()], vec![]);
        assert_eq!(idx.closes(codec, path, path).map(Iterator::count), Some(1));
        // The trait at the same path of the other `core_lib` is not the workspace's: its impls
        // are unknown.
        assert!(idx.closes(other_codec, path, path).is_none());
        // Non-delegating blanket impl must conservatively decline lookup
        let blanket_path = "core_lib::BlanketTrait::run";
        assert!(
            idx.closes(blanket_trait, blanket_path, blanket_path)
                .is_none()
        );
        // A trait of a crate outside the workspace stays open: its impls elsewhere are unknown.
        let sink_path = "ext_lib::Sink::put";
        assert!(idx.closes(sink, sink_path, sink_path).is_none());
        // A trait method with more impls than the bound stays open.
        let wide_path = "core_lib::Wide::run";
        assert!(idx.closes(wide, wide_path, wide_path).is_none());
        // Two workspace members with one `[lib] name`: `plat_b` implements `Codec` as `plat_a`
        // does, at the same path, and another `core_lib` implements its own `Codec`, at the same
        // path as that of `core_lib`. A call closes over both impls of its own trait.
        let mut plat_b = CrateSummaryCache {
            schema_version: 1,
            crate_name: "plat_a".into(),
            stable_crate_id: PLAT_B,
            ..Default::default()
        };
        plat_b.trait_impls.insert(
            codec,
            vec![TraitImplSummary {
                impl_block: ItemId([PLAT_B, 10]),
                method: InstanceId([PLAT_B, 11]),
                ..c1.trait_impls[&codec][0].clone()
            }],
        );
        let mut core_lib_twin = CrateSummaryCache {
            schema_version: 1,
            crate_name: "core_lib".into(),
            stable_crate_id: CORE_LIB_TWIN,
            ..Default::default()
        };
        core_lib_twin.trait_impls.insert(
            codec_twin,
            vec![TraitImplSummary {
                impl_block: ItemId([CORE_LIB_TWIN, 10]),
                method: InstanceId([CORE_LIB_TWIN, 11]),
                ..c1.trait_impls[&codec][0].clone()
            }],
        );
        let idx_twins = WorkspaceChaIndex::merge_from_caches(
            &[core_lib.clone(), c1.clone(), plat_b, core_lib_twin],
            vec![],
        );
        let impl_crates = |method| {
            idx_twins
                .closes(method, path, path)
                .map(|impls| impls.map(|e| e.impl_block.crate_id()).collect::<Vec<_>>())
        };
        assert_eq!(impl_crates(codec), Some(vec![PLAT_A, PLAT_B]));
        assert_eq!(impl_crates(codec_twin), Some(vec![CORE_LIB_TWIN]));

        // Without the cache of its defining crate, a workspace trait counts as one of another crate.
        let idx_partial = WorkspaceChaIndex::merge_from_caches(&[c1.clone()], vec![]);
        assert!(idx_partial.closes(codec, path, path).is_none());

        // A pattern of `--open-trait` that names the trait by its re-export matches its path, not
        // its cache key.
        let idx_open_path = WorkspaceChaIndex::merge_from_caches(
            &[core_lib.clone(), c1.clone()],
            vec!["prelude::Codec".into()],
        );
        assert!(
            idx_open_path
                .closes(codec, path, "core_lib::prelude::Codec::encode")
                .is_none()
        );

        // Explicit `--open-trait` keeps a workspace trait open by segment, not substring.
        let idx_open =
            WorkspaceChaIndex::merge_from_caches(&[core_lib, c1], vec!["core_lib::Codec".into()]);
        assert!(idx_open.closes(codec, path, path).is_none());
        assert!(!idx_open.is_trait_open(
            "core_lib::CodecExtra::encode",
            "core_lib::CodecExtra::encode"
        ));
    }

    #[test]
    fn diff_reports_detects_regressions_and_improvements() {
        let mk_fn = |name: &str, free: bool, alloc: bool| FunctionReportEntry {
            key: name.into(),
            legacy_display_name: None,
            is_local: true,
            effects: if free {
                EffectSummary::bottom()
            } else if alloc {
                EffectSummary::definite(HeapEffects::ALLOCATE)
            } else {
                EffectSummary::unknown()
            },
            hot_effects: None,
            extended_effects: ExtendedEffects::empty(),
            allocation_free: free,
            hot_allocation_free: free,
            asserted_alloc_free: false,
            primary_witness: if free {
                None
            } else {
                Some(vec![name.into(), "Box::new".into()])
            },
            primary_witness_locations: None,
            unknown_witness: None,
            incomplete_reason: None,
            generic_item: None,
        };
        let mk_diag = |func: &str| ExprReportEntry {
            function: func.into(),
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
            witness: vec![func.into(), "Box::new".into()],
            witness_locations: Vec::new(),
        };

        let before = WorkspaceReport::from_crates(vec![CrateReport {
            schema_version: SCHEMA_VERSION,
            crate_name: "demo".into(),
            package: "demo".into(),
            target_kind: TargetKind::Lib,
            is_bin: false,
            functions: vec![
                mk_fn("hot_path", true, false),
                mk_fn("old_alloc", false, true),
            ],
            instances: Vec::new(),
            diagnostics: vec![mk_diag("old_alloc")],
        }]);
        let after = WorkspaceReport::from_crates(vec![CrateReport {
            schema_version: SCHEMA_VERSION,
            crate_name: "demo".into(),
            package: "demo".into(),
            target_kind: TargetKind::Lib,
            is_bin: false,
            functions: vec![
                mk_fn("hot_path", false, true),
                mk_fn("old_alloc", true, false),
            ],
            instances: Vec::new(),
            diagnostics: vec![mk_diag("hot_path")],
        }]);

        let d = diff_reports(&before, &after);
        assert!(d.has_regressions());
        assert_eq!(d.regressions.len(), 1);
        assert_eq!(d.regressions[0].function, "hot_path");
        assert_eq!(d.regressions[0].kind, FunctionDiffKind::BecameAllocating);
        assert_eq!(d.improvements.len(), 1);
        assert_eq!(d.improvements[0].function, "old_alloc");
        assert_eq!(
            d.improvements[0].kind,
            FunctionDiffKind::BecameAllocationFree
        );

        let rendered = render_diff(&d);
        assert!(rendered.contains("Regressions (1):"));
        assert!(rendered.contains("demo::hot_path"));
        assert!(rendered.contains("Improvements (1):"));
        assert!(rendered.contains("demo::old_alloc"));
    }

    #[test]
    fn diff_reports_classifies_changes_of_completeness() {
        type K = FunctionDiffKind;
        let free = EffectSummary::bottom();
        let alloc = EffectSummary::definite(HeapEffects::ALLOCATE);
        // Allocates and calls something unresolved, such as a `dyn` method.
        let alloc_unknown = alloc.join(EffectSummary::unknown());
        // One crate with the function `f`: its effects and its allocation sites.
        let report = |(effects, sites): (EffectSummary, usize)| {
            let diag = ExprReportEntry {
                function: "f".into(),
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
                witness: vec!["f".into(), "Box::new".into()],
                witness_locations: Vec::new(),
            };
            WorkspaceReport::from_crates(vec![CrateReport {
                schema_version: SCHEMA_VERSION,
                crate_name: "demo".into(),
                package: "demo".into(),
                target_kind: TargetKind::Lib,
                is_bin: false,
                functions: vec![FunctionReportEntry {
                    key: "f".into(),
                    legacy_display_name: None,
                    is_local: true,
                    effects,
                    hot_effects: None,
                    extended_effects: ExtendedEffects::empty(),
                    allocation_free: effects.is_alloc_and_realloc_free(),
                    hot_allocation_free: effects.is_alloc_and_realloc_free(),
                    asserted_alloc_free: false,
                    primary_witness: None,
                    primary_witness_locations: None,
                    unknown_witness: None,
                    incomplete_reason: None,
                    generic_item: None,
                }],
                instances: Vec::new(),
                diagnostics: vec![diag; sites],
            }])
        };
        let kinds = |entries: &[FunctionDiff]| entries.iter().map(|e| e.kind).collect::<Vec<_>>();
        // (name, before, after, regressions, improvements)
        let rows: [(&str, _, _, &[K], &[K]); 7] = [
            (
                "allocating turns complete",
                (alloc_unknown, 1),
                (alloc, 1),
                &[],
                &[K::BecameComplete],
            ),
            (
                "allocating turns incomplete",
                (alloc, 1),
                (alloc_unknown, 1),
                &[K::BecameUnknown],
                &[],
            ),
            (
                "allocating stays incomplete",
                (alloc_unknown, 1),
                (alloc_unknown, 1),
                &[],
                &[],
            ),
            (
                "allocation-free turns allocating and incomplete",
                (free, 0),
                (alloc_unknown, 1),
                &[K::BecameAllocating],
                &[],
            ),
            (
                "turns incomplete with fewer sites",
                (alloc, 2),
                (alloc_unknown, 1),
                &[K::BecameUnknown],
                &[],
            ),
            (
                "turns complete with more sites",
                (EffectSummary::unknown(), 0),
                (alloc, 1),
                &[K::MoreAllocationSites],
                &[],
            ),
            (
                "allocating and incomplete turns allocation-free",
                (alloc_unknown, 1),
                (free, 0),
                &[],
                &[K::BecameAllocationFree],
            ),
        ];
        for (name, before, after, regressions, improvements) in rows {
            let d = diff_reports(&report(before), &report(after));
            assert_eq!(kinds(&d.regressions), regressions, "{name}: regressions");
            assert_eq!(kinds(&d.improvements), improvements, "{name}: improvements");
        }
    }

    #[test]
    fn function_queries_match_whole_paths() {
        let mk_fn = |name: &str| FunctionReportEntry {
            key: name.into(),
            legacy_display_name: None,
            is_local: true,
            effects: EffectSummary::bottom(),
            hot_effects: None,
            extended_effects: ExtendedEffects::empty(),
            allocation_free: true,
            hot_allocation_free: true,
            asserted_alloc_free: false,
            primary_witness: None,
            primary_witness_locations: None,
            unknown_witness: None,
            incomplete_reason: None,
            generic_item: None,
        };
        let ws = WorkspaceReport::from_crates(vec![CrateReport {
            schema_version: SCHEMA_VERSION,
            crate_name: "x86_decoder".into(),
            package: "x86_decoder".into(),
            target_kind: TargetKind::Lib,
            is_bin: false,
            functions: vec![
                mk_fn("generated::instruction::Instruction::operand"),
                mk_fn("generated::instruction::Instruction::operands_at_length"),
                mk_fn("Disassembler::<A, D>::decode_at::<S>"),
                mk_fn("<Heap as Source>::size"),
            ],
            instances: Vec::new(),
            diagnostics: Vec::new(),
        }]);
        let names = |query: &str, mode: FunctionMatch| -> Vec<&str> {
            ws.find_functions(query, mode)
                .into_iter()
                .map(|(_, f)| f.key.as_str())
                .collect()
        };

        // Exact: the whole path, not a function whose name starts with it.
        assert_eq!(
            names(
                "generated::instruction::Instruction::operand",
                FunctionMatch::Exact
            ),
            ["generated::instruction::Instruction::operand"]
        );
        assert_eq!(
            names(
                "x86_decoder::generated::instruction::Instruction::operand",
                FunctionMatch::Exact
            ),
            ["generated::instruction::Instruction::operand"]
        );
        assert_eq!(
            names("Instruction::operand", FunctionMatch::Exact),
            [] as [&str; 0]
        );
        // Generic arguments are optional.
        assert_eq!(
            names("Disassembler::decode_at", FunctionMatch::Exact),
            ["Disassembler::<A, D>::decode_at::<S>"]
        );
        assert_eq!(
            names("<Heap as Source>::size", FunctionMatch::Exact),
            ["<Heap as Source>::size"]
        );

        // Prefix: whole path segments.
        assert_eq!(
            names("generated::instruction", FunctionMatch::Prefix).len(),
            2,
            "both functions of the module"
        );
        assert_eq!(
            names("generated::instr", FunctionMatch::Prefix),
            [] as [&str; 0]
        );
        assert_eq!(
            names(
                "generated::instruction::Instruction::operand",
                FunctionMatch::Prefix
            ),
            ["generated::instruction::Instruction::operand"]
        );

        // Substring (`inspect`) keeps finding both.
        assert_eq!(
            names("Instruction::operand", FunctionMatch::Substring).len(),
            2
        );
    }

    #[test]
    fn report_dedup_priority_and_diff_targets_and_dealloc() {
        // 1. Span deduplication keeps HeapAllocation over HeapDeallocation regardless of edge order.
        let mut graph = heapguard_analysis::CallGraph::new();
        let mut add_node = |name: &'static str, is_local: bool| {
            let instance = InstanceId([0, graph.nodes().len() as u64]);
            let name = graph.names.intern_static(name);
            graph.get_or_insert_node(instance, name, None, is_local)
        };
        let caller = add_node("f", true);
        let dealloc = add_node("dealloc", false);
        let alloc = add_node("alloc", false);
        graph.node_mut(caller).has_body = true;
        let dealloc_frame = named(&mut graph.names, "dealloc");
        let alloc_frame = named(&mut graph.names, "alloc");
        {
            let d = graph.node_mut(dealloc);
            d.is_model_derived = true;
            d.local_effects = EffectSummary::definite(HeapEffects::DEALLOCATE);
            d.local_fact = Some(heapguard_analysis::LocalEffectFact {
                kind: AllocationKind::Deallocation,
                size: AbstractSize::Unknown,
                predicate: AbstractPredicate::Always,
                head_span: None,
                witness_tail: vec![dealloc_frame.clone()],
            });
            let a = graph.node_mut(alloc);
            a.is_model_derived = true;
            a.local_effects = EffectSummary::definite(HeapEffects::ALLOCATE);
            a.local_fact = Some(heapguard_analysis::LocalEffectFact {
                kind: AllocationKind::Direct,
                size: AbstractSize::Exact(16),
                predicate: AbstractPredicate::Always,
                head_span: None,
                witness_tail: vec![alloc_frame.clone()],
            });
        }
        let shared_span = SourceSpan {
            file: "src/lib.rs".into(),
            line: 10,
            col: 5,
            byte_start: 10,
            byte_end: 20,
        };
        // Insert Deallocation BEFORE Direct at the identical span.
        graph.add_edge(
            caller,
            heapguard_analysis::CallTarget::Direct(dealloc),
            shared_span.clone(),
            dealloc_frame.name,
            false,
            false,
        );
        graph.add_edge(
            caller,
            heapguard_analysis::CallTarget::Direct(alloc),
            shared_span,
            alloc_frame.name,
            false,
            false,
        );
        let solved =
            heapguard_analysis::solve(&graph, &heapguard_analysis::SolverConfig::default());
        let sites = select_diagnostic_sites(&graph, &solved, DiagnosticFilter::default(), |_| true);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].1.kind, AllocationKind::Direct);

        // 2. diff_reports keeps lib + bin targets distinct and does not classify pure dealloc as
        // Unknown, also against a baseline of HeapGuard 0.1.3, whose reports name no package and
        // no kind of target.
        let mk_entry = |name: &str, effects: EffectSummary| FunctionReportEntry {
            key: name.into(),
            legacy_display_name: None,
            is_local: true,
            allocation_free: effects.is_alloc_and_realloc_free(),
            hot_allocation_free: effects.is_alloc_and_realloc_free(),
            effects,
            hot_effects: None,
            extended_effects: ExtendedEffects::empty(),
            asserted_alloc_free: false,
            primary_witness: None,
            primary_witness_locations: None,
            unknown_witness: None,
            incomplete_reason: None,
            generic_item: None,
        };
        let mk_crate = |package: &str, target_kind, is_bin, function| CrateReport {
            schema_version: SCHEMA_VERSION,
            crate_name: "demo".into(),
            package: package.into(),
            target_kind,
            is_bin,
            functions: vec![function],
            instances: Vec::new(),
            diagnostics: Vec::new(),
        };
        let after = WorkspaceReport::from_crates(vec![
            mk_crate(
                "demo",
                TargetKind::Lib,
                false,
                mk_entry(
                    "drop_only",
                    EffectSummary::definite(HeapEffects::DEALLOCATE),
                ),
            ),
            mk_crate(
                "demo",
                TargetKind::Bin,
                true,
                mk_entry("main", EffectSummary::definite(HeapEffects::ALLOCATE)),
            ),
        ]);
        for (name, package, bin_kind) in [
            ("current", "demo", TargetKind::Bin),
            ("0.1.3 baseline", "", TargetKind::Lib),
        ] {
            let before = WorkspaceReport::from_crates(vec![
                mk_crate(
                    package,
                    TargetKind::Lib,
                    false,
                    mk_entry("drop_only", EffectSummary::bottom()),
                ),
                mk_crate(
                    package,
                    bin_kind,
                    true,
                    mk_entry("main", EffectSummary::bottom()),
                ),
            ]);
            let diff = diff_reports(&before, &after);
            let crates: Vec<&str> = diff.crates.iter().map(|c| c.crate_name.as_str()).collect();
            assert_eq!(crates, ["demo", "demo (bin)"], "{name}");
            let regressions: Vec<(&str, &str)> = diff
                .regressions
                .iter()
                .map(|r| (r.crate_name.as_str(), r.function.as_str()))
                .collect();
            assert_eq!(regressions, [("demo (bin)", "main")], "{name}");
        }

        // Against a baseline of 0.1.3, which held one of two members with the library `demo`,
        // the functions of both members pair with it.
        let before = WorkspaceReport::from_crates(vec![mk_crate(
            "",
            TargetKind::Lib,
            false,
            mk_entry("second", EffectSummary::bottom()),
        )]);
        let after = WorkspaceReport::from_crates(vec![
            mk_crate(
                "a2",
                TargetKind::Lib,
                false,
                mk_entry("second", EffectSummary::definite(HeapEffects::ALLOCATE)),
            ),
            mk_crate(
                "a1",
                TargetKind::Lib,
                false,
                mk_entry("first", EffectSummary::bottom()),
            ),
        ]);
        let diff = diff_reports(&before, &after);
        let regressions: Vec<(&str, &str)> = diff
            .regressions
            .iter()
            .map(|r| (r.crate_name.as_str(), r.function.as_str()))
            .collect();
        assert_eq!(regressions, [("demo", "second")]);
    }
}
