//! Thin Dylint integration and diagnostics frontend for HeapGuard.
//!
//! Treats HIR as the diagnostic presentation layer (respecting `#[allow(...)]` scopes
//! and macro invocation spans) and MIR (`heapguard-rustc` + `heapguard-analysis`) as the
//! interprocedural analysis engine.

#![feature(rustc_private)]
#![feature(default_field_values)]
#![warn(unused_extern_crates)]

dylint_linting::dylint_library!();

extern crate rustc_errors;
extern crate rustc_hir;
extern crate rustc_lint;
extern crate rustc_session;
extern crate rustc_span;

use heapguard_analysis::{EdgeId, SitePriority, site_priority};
use heapguard_report::{
    COLD_PATH_NOTE, CrateReport, CrateSummaryCache, FunctionEffects, LintCategory, LintRunConfig,
    ProjectedDiagnostic, ReportNodes, WorkspaceChaIndex, cache_file_name, project_site,
    report_file_name,
};
use heapguard_rustc::{CrateAnalysis, ExtractorConfig, project_to_user_span};
use rustc_errors::{Diag, DiagCtxtHandle, Diagnostic};
use rustc_hash::{FxHashMap, FxHashSet};
use rustc_hir::{Expr, HirId, def_id::LocalDefId};
use rustc_lint::{LateContext, LateLintPass, Lint, LintStore};
use rustc_session::Session;
use rustc_span::{BytePos, Span};

dylint_linting::declare_lint! {
    /// Direct heap allocation (e.g. `Box::new`, `Vec::with_capacity(N)`, `alloc::alloc::alloc`).
    pub HEAP_ALLOCATION,
    Warn,
    "expression performs a direct heap allocation"
}

dylint_linting::declare_lint! {
    /// Heap reallocation / buffer growth.
    pub HEAP_REALLOCATION,
    Warn,
    "expression may reallocate heap memory"
}

dylint_linting::declare_lint! {
    /// Heap deallocation (e.g. `alloc::alloc::dealloc` or heap-owning drop glue).
    pub HEAP_DEALLOCATION,
    Allow,
    "expression or drop deallocates heap memory"
}

dylint_linting::declare_lint! {
    /// Conditional heap allocation (e.g. `Vec::push` when capacity exhausted, `String::clone`, `format!`).
    pub HEAP_CONDITIONAL_ALLOCATION,
    Warn,
    "expression may conditionally allocate heap memory"
}

dylint_linting::declare_lint! {
    /// Transitive heap allocation inherited across one or more callee edges.
    pub HEAP_TRANSITIVE_ALLOCATION,
    Warn,
    "expression transitively performs a heap allocation through callees"
}

dylint_linting::declare_lint! {
    /// Unknown allocation effect (e.g. unresolved dynamic dispatch, function pointer, or opaque callee).
    pub HEAP_UNKNOWN_EFFECT,
    Warn,
    "expression has an unknown heap allocation effect"
}

dylint_linting::declare_lint! {
    /// Function marked allocation-free (`#[doc(alias = "heapguard::alloc_free")]` or `/// @heapguard:alloc_free`)
    /// may allocate or has unresolved heap effects.
    pub HEAP_ALLOC_FREE_VIOLATION,
    Deny,
    "function marked allocation-free may allocate or has unknown heap effects"
}

dylint_linting::impl_lint_pass!(HeapGuardPass => [
    HEAP_ALLOCATION,
    HEAP_REALLOCATION,
    HEAP_DEALLOCATION,
    HEAP_CONDITIONAL_ALLOCATION,
    HEAP_TRANSITIVE_ALLOCATION,
    HEAP_UNKNOWN_EFFECT,
    HEAP_ALLOC_FREE_VIOLATION,
]);

/// Registers the lints and the pass; Dylint's driver finds the library through this symbol.
// SAFETY: the symbol is unique in the library, and Dylint's driver of the same toolchain calls it
// with the signature that it declares.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Dylint's driver looks the function up by its unmangled name"
)]
#[expect(
    clippy::no_mangle_with_rust_abi,
    reason = "Dylint's driver of the same toolchain calls it with the Rust ABI"
)]
pub fn register_lints(sess: &Session, lint_store: &mut LintStore) {
    dylint_linting::init_config(sess);
    lint_store.register_lints(&[
        HEAP_ALLOCATION,
        HEAP_REALLOCATION,
        HEAP_DEALLOCATION,
        HEAP_CONDITIONAL_ALLOCATION,
        HEAP_TRANSITIVE_ALLOCATION,
        HEAP_UNKNOWN_EFFECT,
        HEAP_ALLOC_FREE_VIOLATION,
    ]);
    lint_store.register_late_lint_pass(Box::new(|_| Box::new(HeapGuardPass::new())));
}

/// Key uniquely identifying a deduplicated diagnostic anchor in source code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct AnchorKey {
    lo: BytePos,
    hi: BytePos,
}

struct PendingDiagnostic {
    owner: LocalDefId,
    span: Span,
    priority: SitePriority,
    projected: ProjectedDiagnostic,
    emitted: bool,
}

/// The late lint pass that analyzes the crate and emits the diagnostics.
struct HeapGuardPass {
    config: LintRunConfig,
    /// Deduplicated diagnostics keyed by `(enclosing_fn, projected_span)` so macro expansions
    /// (e.g. `format!()`, `vec![]`) emit a single diagnostic at the macro invocation site.
    pending: FxHashMap<AnchorKey, PendingDiagnostic>,
    /// Deterministic emission order matching MIR / source order.
    order: Vec<AnchorKey>,
    /// Violations of in-source `alloc_free` markers to emit in `check_crate_post`.
    alloc_free_violations: Vec<(LocalDefId, Span, ProjectedDiagnostic)>,
    /// Structured JSON report prepared in `check_crate` and written in `check_crate_post`.
    report: Option<CrateReport>,
    /// Cross-crate summary cache prepared in `check_crate` and written in `check_crate_post`.
    summary_cache: Option<CrateSummaryCache>,
}

impl HeapGuardPass {
    /// The pass with the configuration of `dylint.toml` and `HEAPGUARD_CONFIG_PATH` / `HEAPGUARD_*`.
    fn new() -> Self {
        let mut config: LintRunConfig = dylint_linting::config_or_default(env!("CARGO_PKG_NAME"));
        config.overlay_env();
        Self {
            config,
            pending: FxHashMap::default(),
            order: Vec::new(),
            alloc_free_violations: Vec::new(),
            report: None,
            summary_cache: None,
        }
    }

    fn extractor_config(&self) -> ExtractorConfig {
        let mut external_caches = Vec::new();
        for path in &self.config.summary_cache_paths {
            if let Ok(cache) = CrateSummaryCache::load_json(path) {
                external_caches.push(cache);
            }
        }
        if let Some(cache_dir) = &self.config.cache_dir {
            external_caches.extend(CrateSummaryCache::load_dir(cache_dir));
        }
        let cha_index = self
            .config
            .cha_index_path
            .as_ref()
            .and_then(|p| WorkspaceChaIndex::load_json(p).ok());
        ExtractorConfig {
            max_call_depth: self.config.max_call_depth,
            max_fn_targets: self.config.max_fn_targets,
            include_unwind_paths: self.config.include_unwind_paths,
            include_drops: self.config.include_drops,
            custom_allocators: self.config.custom_allocators.clone(),
            assume_alloc_free: self.config.assume_alloc_free.clone(),
            external_caches,
            cha_index,
        }
    }
}

impl Default for HeapGuardPass {
    fn default() -> Self {
        Self::new()
    }
}

impl<'tcx> LateLintPass<'tcx> for HeapGuardPass {
    fn check_crate(&mut self, cx: &LateContext<'tcx>) {
        let tcx = cx.tcx;
        let crate_sym = tcx.crate_name(rustc_hir::def_id::LOCAL_CRATE);
        let crate_name = crate_sym.as_str();
        // Skip Cargo `build.rs` scripts so workspace reports focus on target library/binary crates.
        if crate_name == "build_script_build" {
            return;
        }
        let extractor_cfg = self.extractor_config();
        let analysis = CrateAnalysis::analyze_crate(tcx, &extractor_cfg);

        let filter = self.config.filter();

        // Index all non-free edges by `(owner, projected_span)` and deduplicate macro expansions
        // only when terminal diagnostics are enabled.
        if !self.config.quiet {
            let mut edges: Vec<EdgeId> = analysis.edge_owners.keys().copied().collect();
            edges.sort_by_key(|edge_id| {
                let span = analysis.edge_spans[edge_id];
                (span.lo(), span.hi(), edge_id.0)
            });

            for edge_id in edges {
                let Some(site) = analysis.result.edge_sites.get(&edge_id) else {
                    continue;
                };
                let owner = analysis.edge_owners[&edge_id];
                if self.config.skip_derive_macros && analysis.derive_owners.contains(&owner) {
                    continue;
                }
                let span = analysis.edge_spans[&edge_id];
                if span.is_dummy() {
                    continue;
                }
                if !filter.allows(LintCategory::from_allocation_kind(site.kind), site.cold) {
                    continue;
                }
                let projected = project_site(site, &analysis.result.witnesses);
                let key = AnchorKey {
                    lo: span.lo(),
                    hi: span.hi(),
                };
                let priority = site_priority(site);
                match self.pending.get_mut(&key) {
                    None => {
                        self.order.push(key);
                        self.pending.insert(
                            key,
                            PendingDiagnostic {
                                owner,
                                span,
                                priority,
                                projected,
                                emitted: false,
                            },
                        );
                    }
                    Some(existing) => {
                        // Macro expansion deduplication: keep the highest-signal allocation diagnostic
                        // using the same canonical `site_priority` as `heapguard-report`.
                        if priority < existing.priority {
                            existing.owner = owner;
                            existing.priority = priority;
                            existing.projected = projected;
                        }
                    }
                }
            }
        }

        let skip_nodes: FxHashSet<heapguard_analysis::NodeId> = if self.config.skip_derive_macros {
            analysis
                .derive_owners
                .iter()
                .filter_map(|owner| analysis.local_nodes.get(owner).copied())
                .collect()
        } else {
            FxHashSet::default()
        };
        let alloc_free_nodes: FxHashSet<heapguard_analysis::NodeId> = analysis
            .alloc_free_owners
            .iter()
            .filter_map(|owner| analysis.local_nodes.get(owner).copied())
            .collect();

        if !self.config.quiet {
            for &owner in &analysis.alloc_free_owners {
                let Some(&node_id) = analysis.local_nodes.get(&owner) else {
                    continue;
                };
                let Some(function) =
                    FunctionEffects::of(&analysis.result, node_id, &analysis.async_bodies)
                else {
                    continue;
                };
                if !function.is_allocation_free(filter.ignore_cold) {
                    let span = tcx.def_span(owner.to_def_id());
                    let projected = if let Some(site) = function.primary_site {
                        let mut p = project_site(site, &analysis.result.witnesses);
                        p.headline = format!(
                            "Allocation-free violation in `{}` · {}",
                            function.summary.display_name, p.headline
                        );
                        p
                    } else {
                        ProjectedDiagnostic {
                            category: LintCategory::HeapUnknownEffect,
                            headline: format!(
                                "Allocation-free violation in `{}` · unresolved or allocating effect",
                                function.summary.display_name
                            ),
                            witness_tree: String::new(),
                            condition_note: None,
                            size_note: None,
                            call_edges: 0,
                            cold: false,
                        }
                    };
                    self.alloc_free_violations.push((owner, span, projected));
                }
            }
        }

        if self.config.report_path.is_some() || self.config.report_dir.is_some() {
            let mut report = CrateReport::build_with_options(
                crate_name,
                &analysis.graph,
                &analysis.result,
                ReportNodes {
                    skip: &skip_nodes,
                    asserted_alloc_free: &alloc_free_nodes,
                    async_bodies: &analysis.async_bodies,
                    polymorphic_body_instances: &analysis.polymorphic_body_instances,
                },
                filter,
            );
            report.is_bin = tcx.entry_fn(()).is_some();
            self.report = Some(report);
        }
        if self.config.cache_out_path.is_some() || self.config.cache_dir.is_some() {
            let mut cache = CrateSummaryCache::from_analysis(
                crate_name,
                tcx.stable_crate_id(rustc_hir::def_id::LOCAL_CRATE).as_u64(),
                &analysis.graph,
                &analysis.result,
            );
            cache.trait_impls = analysis.local_trait_impls;
            cache.unresolved_virtual_methods = analysis.unresolved_virtual_methods;
            self.summary_cache = Some(cache);
        }
    }

    fn check_expr(&mut self, cx: &LateContext<'tcx>, expr: &'tcx Expr<'tcx>) {
        if self.config.quiet {
            return;
        }
        let proj = project_to_user_span(expr.span);
        if proj.is_dummy() {
            return;
        }
        let key = AnchorKey {
            lo: proj.lo(),
            hi: proj.hi(),
        };
        if let Some(entry) = self.pending.get_mut(&key)
            && !entry.emitted
            && entry.owner == expr.hir_id.owner.def_id
        {
            entry.emitted = true;
            emit_diagnostic(cx, expr.hir_id, entry.span, &entry.projected);
        }
    }

    fn check_crate_post(&mut self, cx: &LateContext<'tcx>) {
        if !self.config.quiet {
            // `self.order` contains unique `AnchorKey { lo, hi }` entries inserted into `pending`.
            for key in &self.order {
                if let Some(entry) = self.pending.get_mut(key)
                    && !entry.emitted
                {
                    entry.emitted = true;
                    let owner_hir_id = cx.tcx.local_def_id_to_hir_id(entry.owner);
                    emit_diagnostic(cx, owner_hir_id, entry.span, &entry.projected);
                }
            }

            for (owner, span, projected) in &self.alloc_free_violations {
                let owner_hir_id = cx.tcx.local_def_id_to_hir_id(*owner);
                cx.tcx.emit_node_span_lint(
                    HEAP_ALLOC_FREE_VIOLATION,
                    owner_hir_id,
                    *span,
                    HeapGuardDiag(projected),
                );
            }
        }

        if self.report.is_none() && self.summary_cache.is_none() {
            return;
        }

        let crate_sym = cx.tcx.crate_name(rustc_hir::def_id::LOCAL_CRATE);
        let crate_name = crate_sym.as_str();
        let is_bin = self
            .report
            .as_ref()
            .map_or_else(|| cx.tcx.entry_fn(()).is_some(), |r| r.is_bin);

        if let Some(report) = &self.report {
            let report_path = self.config.report_path.clone().or_else(|| {
                self.config
                    .report_dir
                    .as_ref()
                    .map(|dir| dir.join(report_file_name(crate_name, is_bin)))
            });
            if let Some(path) = report_path
                && let Err(err) = report.save_json(&path)
            {
                cx.tcx.dcx().warn(format!(
                    "heapguard: failed to write the JSON report: {}",
                    error_chain(&err)
                ));
            }
        }

        // Write optional cross-crate summary cache (use `.bin.cache.json` for binaries so
        // binary crates export their trait impls for `--closed-world` without clobbering a
        // library crate of the same name).
        if let Some(cache) = &self.summary_cache {
            let cache_path = self.config.cache_out_path.clone().or_else(|| {
                self.config
                    .cache_dir
                    .as_ref()
                    .map(|dir| dir.join(cache_file_name(crate_name, is_bin)))
            });
            if let Some(path) = cache_path
                && let Err(err) = cache.save_json(&path)
            {
                cx.tcx.dcx().warn(format!(
                    "heapguard: failed to write the summary cache: {}",
                    error_chain(&err)
                ));
            }
        }
    }
}

fn lint_for_category(category: LintCategory) -> &'static Lint {
    match category {
        LintCategory::HeapAllocation => HEAP_ALLOCATION,
        LintCategory::HeapReallocation => HEAP_REALLOCATION,
        LintCategory::HeapDeallocation => HEAP_DEALLOCATION,
        LintCategory::HeapConditionalAllocation => HEAP_CONDITIONAL_ALLOCATION,
        LintCategory::HeapTransitiveAllocation => HEAP_TRANSITIVE_ALLOCATION,
        LintCategory::HeapUnknownEffect => HEAP_UNKNOWN_EFFECT,
    }
}

struct HeapGuardDiag<'b>(&'b ProjectedDiagnostic);

impl<'a> Diagnostic<'a> for HeapGuardDiag<'_> {
    fn into_diag(self, dcx: DiagCtxtHandle<'a>, level: rustc_errors::Level) -> Diag<'a> {
        let mut diag = Diag::new(dcx, level, self.0.headline.clone());
        if !self.0.witness_tree.is_empty() {
            diag.note(format!("allocation witness:\n{}", self.0.witness_tree));
        }
        if let Some(cond) = &self.0.condition_note {
            diag.note(cond.clone());
        }
        if let Some(size) = &self.0.size_note {
            diag.note(size.clone());
        }
        if self.0.cold {
            diag.note(COLD_PATH_NOTE);
        }
        diag
    }
}

fn emit_diagnostic(
    cx: &LateContext<'_>,
    hir_id: HirId,
    span: Span,
    projected: &ProjectedDiagnostic,
) {
    let lint = lint_for_category(projected.category);
    cx.tcx
        .emit_node_span_lint(lint, hir_id, span, HeapGuardDiag(projected));
}

/// `err` and each of its sources, joined by `: `.
fn error_chain(err: &dyn std::error::Error) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        out.push_str(": ");
        out.push_str(&cause.to_string());
        source = cause.source();
    }
    out
}

#[cfg(test)]
mod tests {
    use heapguard_report::{CrateReport, CrateSummaryCache};
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use std::sync::Once;

    /// Points Dylint at the workspace's `heapguard-driver`. Dylint's driver builder would build
    /// `dylint_driver` from crates.io, which does not compile on the pinned nightly; it takes a
    /// driver that is already in `$DYLINT_HOME/drivers/<toolchain>/` instead. That directory is
    /// under the target directory, so the tests leave `~/.dylint_drivers` alone.
    fn use_workspace_driver() {
        static DRIVER: Once = Once::new();
        DRIVER.call_once(|| {
            // `<target>/<profile>/deps/<test>`
            let exe = std::env::current_exe().expect("test executable path");
            let target = exe.ancestors().nth(3).expect("target directory");
            let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let status = Command::new(cargo)
                .args(["build", "-p", "heapguard-driver", "--target-dir"])
                .arg(target)
                .current_dir(&workspace)
                .status()
                .expect("run `cargo build -p heapguard-driver`");
            assert!(status.success(), "`cargo build -p heapguard-driver` failed");

            let built = target
                .join("debug")
                .join(format!("dylint-driver{}", std::env::consts::EXE_SUFFIX));
            let home = target.join("dylint");
            let dir = home.join("drivers").join(env!("RUSTUP_TOOLCHAIN"));
            fs::create_dir_all(&dir).expect("create the driver directory");
            // Dylint runs `dylint-driver`; Windows needs the `.exe` name as well.
            for name in ["dylint-driver", "dylint-driver.exe"] {
                fs::copy(&built, dir.join(name)).expect("copy dylint-driver");
            }
            #[expect(
                unsafe_code,
                reason = "the tests point Dylint at the driver of this build through the environment"
            )]
            // SAFETY: set once, before any test of this binary starts Dylint, which reads it.
            unsafe {
                std::env::set_var("DYLINT_HOME", &home);
            }
        });
    }

    #[test]
    fn ui_tests() {
        use_workspace_driver();
        dylint_testing::ui::Test::src_base(env!("CARGO_PKG_NAME"), "ui")
            .rustc_flags(["--edition=2024"])
            .run();
    }

    #[test]
    fn structured_json_report_and_summary_cache() {
        use_workspace_driver();
        let dir = tempfile::tempdir().expect("create tempdir");
        let report_path = dir.path().join("report.json");
        let cache_path = dir.path().join("summary_cache.json");
        let ui_dir = dir.path().join("ui_report");
        fs::create_dir_all(&ui_dir).expect("create ui_report dir");

        fs::write(
            ui_dir.join("sample.rs"),
            r"//! A function that allocates, one that does not, and one that only frees.

fn alloc_u64() -> Box<u64> {
    Box::new(42u64)
}

fn free_fn(x: u64) -> u64 {
    x + 1
}

fn drop_vec(v: Vec<u64>) -> usize {
    v.len()
}

fn main() {
    let _ = alloc_u64();
    let _ = free_fn(1);
    let _ = drop_vec(Vec::new());
}
",
        )
        .expect("write sample.rs");

        fs::write(
            ui_dir.join("sample.stderr"),
            r"warning: Heap allocation · 8 bytes
  --> $DIR/sample.rs:4:5
   |
LL |     Box::new(42u64)
   |     ^^^^^^^^^^^^^^^
   |
   = note: allocation witness:
           alloc_u64()
             └─ std::boxed::Box::<u64>::new()
                  └─ alloc::alloc::exchange_malloc()
                       └─ allocator::allocate()
   = note: allocation size: 8 bytes
   = note: `#[warn(heap_allocation)]` on by default

warning: Transitive allocation · 1 call edge
  --> $DIR/sample.rs:16:13
   |
LL |     let _ = alloc_u64();
   |             ^^^^^^^^^^^
   |
   = note: allocation witness:
           main()
             └─ alloc_u64()
                  └─ std::boxed::Box::<u64>::new()
                       └─ alloc::alloc::exchange_malloc()
                            └─ allocator::allocate()
   = note: allocation size: 8 bytes
   = note: `#[warn(heap_transitive_allocation)]` on by default

warning: 2 warnings emitted

",
        )
        .expect("write sample.stderr");

        let toml_cfg = format!(
            "[heapguard_lint]\nreport_path = {:?}\ncache_out_path = {:?}\n",
            report_path.to_string_lossy(),
            cache_path.to_string_lossy()
        );

        dylint_testing::ui::Test::src_base(env!("CARGO_PKG_NAME"), &ui_dir)
            .dylint_toml(toml_cfg)
            .run();

        let report_raw = fs::read_to_string(&report_path).expect("read generated JSON report");
        let report: CrateReport =
            serde_json::from_str(&report_raw).expect("deserialize CrateReport");
        assert_eq!(report.schema_version, 1);
        assert!(
            report
                .functions
                .iter()
                .any(|f| f.display_name == "alloc_u64" && f.effects.may_allocate())
        );
        assert!(
            report
                .functions
                .iter()
                .any(|f| f.display_name == "free_fn" && f.allocation_free)
        );
        // A deallocation does not make a function allocating, as for `--deny-alloc`.
        assert!(report.functions.iter().any(|f| f.display_name == "drop_vec"
            && f.effects.may_deallocate()
            && f.allocation_free));
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.headline == "Heap allocation · 8 bytes")
        );

        let cache = CrateSummaryCache::load_json(&cache_path).expect("load CrateSummaryCache");
        assert_eq!(cache.schema_version, 1);
        assert!(cache.summaries.contains_key("alloc_u64"));
        assert!(cache.summaries["alloc_u64"].effects.may_allocate());
        assert!(cache.summaries["free_fn"].effects.is_allocation_free());
    }
}
